//! JS templates for Stalker-based instrumentation.
//!
//! These build pure-JS scripts (no Java bridge) that the
//! gadget runs to drive Frida's Stalker code-tracer. The
//! script does in-process aggregation — host doesn't see
//! per-block events — so a few seconds of coverage on a
//! busy thread stays well inside frida-core's `send` limits.

use std::fmt::Write as _;

/// Render a basic-block coverage script.
///
/// * `tids`        — explicit list of thread ids to follow.
///   Empty list ⇒ default behaviour: follow the target's main
///   thread (Linux/Android: TID == pid). Pass `[tid1, tid2]`
///   to instrument background threads (binder, networking,
///   image decoding) that the main-thread default misses.
/// * `modules`     — whitelist of module names. Blocks outside
///   these modules are still counted by Stalker but discarded
///   in the JS-side filter so the host never sees them. Empty
///   list ⇒ keep everything (useful for tiny processes; almost
///   never what you want on Android).
/// * `duration_ms` — how long to follow before stopping and
///   flushing the table back.
///
/// The script `send`s a `stalker-coverage-init` message
/// immediately reporting which threads actually got followed
/// (Stalker.follow can refuse on some threads), then one final
/// `stalker-coverage` message with the per-block hit table.
/// `offset` is the byte offset from the module's runtime base
/// — which equals the file vaddr for ET_DYN binaries (every
/// .so), so it can be fed straight into `bundle.symbol_at`.
pub fn render_coverage_script(tids: &[u32], modules: &[String], duration_ms: u64) -> String {
    let modules_js = render_string_array(modules);
    let tids_js = render_u32_array(tids);
    let mut s = String::with_capacity(2048);
    let _ = writeln!(s, "(function () {{");
    let _ = writeln!(s, "  const WANT = {modules_js};");
    let _ = writeln!(s, "  const DURATION = {duration_ms};");
    let _ = writeln!(s, "  const TIDS_ARG = {tids_js};");
    s.push_str(COVERAGE_BODY);
    let _ = writeln!(s, "}})();");
    s
}

/// JSON-array-of-strings literal, safe to splice into JS.
fn render_string_array(names: &[String]) -> String {
    // serde handles escaping; the result is valid JS too.
    serde_json::to_string(names).unwrap_or_else(|_| "[]".to_string())
}

/// JSON-array-of-numbers literal, safe to splice into JS.
fn render_u32_array(values: &[u32]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".to_string())
}

const COVERAGE_BODY: &str = r#"
  const want = (name) => WANT.length === 0 || WANT.indexOf(name) !== -1;

  // Exclude system libraries from Stalker instrumentation.
  // Instrumenting libc/libart/etc. forces every syscall and
  // every Java↔native transition through the transform
  // callback, which on a render-loop NDK app (60 Hz vsync)
  // is enough overhead to ANR or crash the target.
  //
  // We still *collect* hits in these modules — they just
  // aren't rewritten, so any block executing inside them
  // runs at native speed. Coverage shows the entry/exit
  // points but not the internal flow, which is exactly
  // what you want when reverse-engineering: the app's own
  // code, not libc's.
  const STALKER_EXCLUDE_PATTERNS = [
    /^libc\.so$/,
    /^libm\.so$/,
    /^libdl\.so$/,
    /^libdl_android\.so$/,
    /^libc\+\+\.so$/,
    /^libc\+\+_shared\.so$/,
    /^libart\.so$/,
    /^libartbase\.so$/,
    /^libartpalette\.so$/,
    /^libandroid_runtime\.so$/,
    /^libbinder\.so$/,
    /^libbase\.so$/,
    /^liblog\.so$/,
    /^libutils\.so$/,
    /^libcutils\.so$/,
    /^linker(64)?$/,
    /^ld-android\.so$/,
    /^frida-agent-/,
    /^libfrida-/,
  ];
  Process.enumerateModules().forEach(function (m) {
    if (STALKER_EXCLUDE_PATTERNS.some(function (re) { return re.test(m.name); })) {
      try {
        Stalker.exclude({ base: m.base, size: m.size });
      } catch (e) { /* best-effort */ }
    }
  });

  // One range entry per kept module; checked in a tight loop
  // on every block so we keep it flat instead of building a
  // map. With 50–100 modules this is plenty fast.
  const ranges = [];
  Process.enumerateModules().forEach(function (m) {
    if (want(m.name)) {
      ranges.push({ name: m.name, base: m.base, end: m.base.add(m.size) });
    }
  });

  // In-process hit table. Keying on a string ("modIdx:offset")
  // is much faster than nested objects under V8 and uses less
  // memory than a Map keyed on NativePointer.
  const hits = new Map();

  // Resolve threads to follow.
  //
  //   * Explicit list (TIDS_ARG non-empty): follow exactly
  //     those. Filter out the script's own thread; Stalker
  //     on it would capture frida-core internals only and
  //     risks deadlocking the event loop.
  //
  //   * Default: follow the target's main thread plus a
  //     short list of "app worker" threads — NDK render
  //     loops live on `RenderThread` not main, so following
  //     only main misses them. We skip GC/JIT/binder/HW
  //     worker threads since they're system noise; and cap
  //     the total at MAX_FOLLOW so a process with hundreds
  //     of threads doesn't deadlock the JS event loop the
  //     way "follow everything" did in earlier testing.
  const myTid = Process.getCurrentThreadId();
  const MAX_FOLLOW = 8;
  // Name patterns we consider "user-relevant" worker
  // threads. The main thread (TID == pid) is always
  // included regardless of name.
  const FOLLOW_NAME_PATTERNS = [
    /^RenderThread$/,
    /^GLThread/,
    /^Thread-\d+$/,
    /^pool-/,
    /^OkHttp/,
    /^kotlinx\.coroutines/,
  ];
  let followTids;
  let candidateThreadNames = [];
  if (TIDS_ARG.length > 0) {
    followTids = TIDS_ARG.filter(function (t) { return t !== myTid; });
  } else {
    const mainTid = Process.id;
    const picked = [];
    if (mainTid !== myTid) picked.push(mainTid);
    Process.enumerateThreads().forEach(function (t) {
      candidateThreadNames.push({ id: t.id, name: t.name, state: t.state });
      if (picked.length >= MAX_FOLLOW) return;
      if (t.id === myTid || t.id === mainTid) return;
      if (FOLLOW_NAME_PATTERNS.some(function (re) { return re.test(t.name); })) {
        picked.push(t.id);
      }
    });
    followTids = picked;
  }
  // followTids is what we actually Stalker.follow on. The
  // candidateThreadNames list is shipped in the init message
  // for diagnostics — useful when "0 hits" is the result.

  const transform = function (iterator) {
    const first = iterator.next();
    if (first !== null) {
      const addr = first.address;
      for (let i = 0; i < ranges.length; i++) {
        const r = ranges[i];
        if (addr.compare(r.base) >= 0 && addr.compare(r.end) < 0) {
          const key = i + ':' + addr.sub(r.base).toString(16);
          hits.set(key, (hits.get(key) || 0) + 1);
          break;
        }
      }
      iterator.keep();
    }
    let inst;
    while ((inst = iterator.next()) !== null) {
      iterator.keep();
    }
  };

  const followOpts = { events: { compile: true }, transform: transform };
  const followErrors = [];
  const followedActually = [];
  followTids.forEach(function (t) {
    try {
      Stalker.follow(t, followOpts);
      followedActually.push(t);
    } catch (e) {
      followErrors.push({ tid: t, error: String(e) });
    }
  });
  // Tell the host immediately what we managed to follow so a
  // hang during the recording window doesn't look identical
  // to a configuration error.
  send({
    kind: 'stalker-coverage-init',
    requested_tids: followTids,
    followed_tids: followedActually,
    errors: followErrors,
    modules: ranges.map(function (r) { return r.name; }),
    candidate_threads: candidateThreadNames,
  });

  setTimeout(function () {
    followTids.forEach(function (t) {
      try { Stalker.unfollow(t); } catch (e) {}
    });
    try { Stalker.flush(); } catch (e) {}
    // Also stop the GC retaining instrumented blocks — calls
    // back through `unfollow` need this to release resources
    // before the script unloads, otherwise frida-core's
    // teardown blocks waiting for Stalker to quiesce.
    try { Stalker.garbageCollect(); } catch (e) {}
    const rows = [];
    hits.forEach(function (count, key) {
      const sep = key.indexOf(':');
      const modIdx = parseInt(key.substring(0, sep), 10);
      const offset = key.substring(sep + 1);
      rows.push({
        module: ranges[modIdx].name,
        offset: '0x' + offset,
        hits: count,
      });
    });
    send({
      kind: 'stalker-coverage',
      followed_tids: followTids,
      rows: rows,
    });
  }, DURATION);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_with_modules_and_tids() {
        let js = render_coverage_script(
            &[12345, 67890],
            &["libfoo.so".into(), "libbar.so".into()],
            500,
        );
        assert!(js.contains("[\"libfoo.so\",\"libbar.so\"]"));
        assert!(js.contains("const DURATION = 500;"));
        assert!(js.contains("const TIDS_ARG = [12345,67890];"));
        assert!(js.contains("Stalker.follow"));
    }

    #[test]
    fn renders_with_defaults() {
        let js = render_coverage_script(&[], &[], 1000);
        assert!(js.contains("const WANT = [];"));
        assert!(js.contains("const TIDS_ARG = [];"));
        assert!(js.contains("const DURATION = 1000;"));
    }

    #[test]
    fn escapes_module_names() {
        // A module name with a quote is malformed in practice
        // but we still want safe escaping rather than broken JS.
        let js = render_coverage_script(&[], &["evil\".so".into()], 100);
        // serde escapes it: "evil\".so" -> "evil\\\".so"
        assert!(js.contains("evil\\\""));
    }
}
