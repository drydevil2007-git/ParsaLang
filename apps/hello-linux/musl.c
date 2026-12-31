#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>

int main(int argc, char **argv) {
    printf("[real-linux] Hello from a real musl libc aarch64 binary!\n");
    printf("[real-linux] argc=%d argv[1]=%s\n", argc, argc > 1 ? argv[1] : "(none)");
    char *buf = malloc(4096);
    if (!buf) return 2;
    snprintf(buf, 4096, "malloc works, pid=%d", (int)getpid());
    printf("[real-linux] %s\n", buf);
    free(buf);
    FILE *f = fopen("/tmp/musl-test.txt", "w");
    if (!f) { printf("[real-linux] fopen write failed\n"); return 3; }
    fprintf(f, "hello from musl stdio\n");
    fclose(f);
    f = fopen("/tmp/musl-test.txt", "r");
    if (!f) { printf("[real-linux] fopen read failed\n"); return 4; }
    char line[128] = {0};
    if (!fgets(line, sizeof line, f)) { printf("[real-linux] fgets failed\n"); return 5; }
    fclose(f);
    printf("[real-linux] read back: %s", line);
    unlink("/tmp/musl-test.txt");
    printf("[real-linux] all real-libc checks passed, exit 11\n");
    return 11;
}
