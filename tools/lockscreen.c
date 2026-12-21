// Locks the screen immediately (same as Ctrl+Cmd+Q). Bound to shift+cmd-l in skhdrc.
// `lockscreen --check` only verifies the private symbol resolves.
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    void *h = dlopen("/System/Library/PrivateFrameworks/login.framework/login", RTLD_LAZY);
    int (*lock)(void) = h ? (int (*)(void))dlsym(h, "SACLockScreenImmediate") : NULL;
    if (!lock) { fprintf(stderr, "lockscreen: SACLockScreenImmediate not found\n"); return 1; }
    if (argc > 1 && strcmp(argv[1], "--check") == 0) { puts("ok"); return 0; }
    return lock();
}
