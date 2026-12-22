__declspec(dllexport) int glass_add(int a, int b) {
    return a + b;
}

__declspec(dllexport) int glass_branch(int x) {
    if (x > 10) {
        return glass_add(x, 2);
    }
    return glass_add(x, 4);
}

__declspec(dllexport) int glass_loop(int n) {
    int sum = 0;
    for (int i = 0; i < n; i++) {
        sum += i;
    }
    return sum;
}

int DllMainCRTStartup(void *instance, unsigned long reason, void *reserved) {
    (void)instance;
    (void)reason;
    (void)reserved;
    return 1;
}
