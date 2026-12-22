int glass_add(int a, int b) {
    return a + b;
}

int glass_branch(int value) {
    if (value == 0) {
        return 1;
    }
    return glass_add(value, 2);
}
