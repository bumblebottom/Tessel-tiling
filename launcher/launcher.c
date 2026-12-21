// Tessel.app's executable: a tiny launcher that never changes. It starts the real
// daemon (~/.local/bin/tessel daemon) as a child. macOS attributes the child's
// Accessibility use to this signed app ("responsible process"), so the daemon can be
// rebuilt freely without re-signing or re-granting permission.
#include <ApplicationServices/ApplicationServices.h>
#include <errno.h>
#include <pwd.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static volatile sig_atomic_t child = 0;
static volatile sig_atomic_t pending_sig = 0;

static void forward(int sig) {
    if (child > 0) kill(child, sig);
    else pending_sig = sig; // arrived before the spawn finished: deliver it after
}

int main(int argc, char **argv) {
    // launchd doesn't always set HOME; fall back to the account's home directory and
    // pass it on (the daemon reads its config and saved layout from there)
    const char *home = getenv("HOME");
    if (!home || !*home) {
        struct passwd *pw = getpwuid(getuid());
        if (!pw || !pw->pw_dir) {
            fprintf(stderr, "tessel launcher: no home directory\n");
            return 1;
        }
        home = pw->pw_dir;
        setenv("HOME", home, 1);
    }
    char path[1024];
    snprintf(path, sizeof path, "%s/.local/bin/tessel", home);
    // Pass our arguments through; default to "daemon".
    char *args[64];
    int n = 0;
    args[n++] = path;
    if (argc > 1) {
        for (int i = 1; i < argc && n < 63; i++) args[n++] = argv[i];
    } else {
        args[n++] = "daemon";
    }
    args[n] = NULL;
    fprintf(stderr, "tessel launcher: accessibility %s\n", AXIsProcessTrusted() ? "granted" : "NOT granted");
    signal(SIGTERM, forward);
    signal(SIGINT, forward);
    signal(SIGHUP, forward);
    pid_t pid = 0;
    int rc = posix_spawn(&pid, path, NULL, NULL, args, environ);
    if (rc != 0) { // posix_spawn returns the error; it does not set errno
        fprintf(stderr, "tessel launcher: spawn %s: %s\n", path, strerror(rc));
        return 1;
    }
    child = pid;
    if (pending_sig) kill(pid, pending_sig);
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return 1;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
}
