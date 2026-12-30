/*
 * fs.c — Linux filesystem/pipe syscall fixture for ParsaOS.
 *
 * Freestanding aarch64 static PIE (same build flags as hello.c,
 * built by tools/build_hello_elf.sh into apps/hello-linux/fs.elf and
 * seeded into ramfs as /fs.elf). Exercises the writable ramfs and
 * fd layer through the Linux compatibility profile: openat create/
 * trunc/append/excl/directory, write/read/lseek, fstat/newfstatat/
 * faccessat, mkdirat, getdents64, renameat, unlinkat (file + dir +
 * ENOTEMPTY), ftruncate, pipe2, dup, dup3, fcntl, nanosleep.
 * Prints one "[fs-elf] ..." line per group; exit_group(9) on success,
 * 1 on the first failure.
 */

typedef unsigned long u64;
typedef long i64;
typedef unsigned int u32;
typedef unsigned short u16;
typedef unsigned char u8;

#define SYS_dup 23
#define SYS_dup3 24
#define SYS_fcntl 25
#define SYS_mkdirat 34
#define SYS_unlinkat 35
#define SYS_renameat 38
#define SYS_ftruncate 46
#define SYS_faccessat 48
#define SYS_openat 56
#define SYS_close 57
#define SYS_pipe2 59
#define SYS_getdents64 61
#define SYS_lseek 62
#define SYS_read 63
#define SYS_write 64
#define SYS_newfstatat 79
#define SYS_fstat 80
#define SYS_exit_group 94
#define SYS_nanosleep 101

#define AT_FDCWD ((u64)-100)
#define AT_REMOVEDIR 0x200

#define O_RDONLY 0
#define O_WRONLY 1
#define O_RDWR 2
#define O_CREAT 0x40
#define O_EXCL 0x80
#define O_TRUNC 0x200
#define O_APPEND 0x400
#define O_DIRECTORY 0x10000

#define ENOENT (-2)
#define EBADF (-9)
#define EEXIST (-17)
#define ENOTDIR (-20)
#define EISDIR (-21)
#define EINVAL (-22)
#define ESPIPE (-29)
#define ENOTEMPTY (-39)

static i64 sys1(u64 nr, u64 a) {
    register u64 x8 __asm__("x8") = nr;
    register u64 x0 __asm__("x0") = a;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8) : "memory");
    return (i64)x0;
}
static i64 sys2(u64 nr, u64 a, u64 b) {
    register u64 x8 __asm__("x8") = nr;
    register u64 x0 __asm__("x0") = a;
    register u64 x1 __asm__("x1") = b;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    return (i64)x0;
}
static i64 sys3(u64 nr, u64 a, u64 b, u64 c) {
    register u64 x8 __asm__("x8") = nr;
    register u64 x0 __asm__("x0") = a;
    register u64 x1 __asm__("x1") = b;
    register u64 x2 __asm__("x2") = c;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
    return (i64)x0;
}
static i64 sys4(u64 nr, u64 a, u64 b, u64 c, u64 d) {
    register u64 x8 __asm__("x8") = nr;
    register u64 x0 __asm__("x0") = a;
    register u64 x1 __asm__("x1") = b;
    register u64 x2 __asm__("x2") = c;
    register u64 x3 __asm__("x3") = d;
    __asm__ volatile("svc #0"
                     : "+r"(x0)
                     : "r"(x8), "r"(x1), "r"(x2), "r"(x3)
                     : "memory");
    return (i64)x0;
}

void *memcpy(void *dst, const void *src, u64 n) {
    char *d = dst;
    const char *s = src;
    for (u64 i = 0; i < n; i++) d[i] = s[i];
    return dst;
}
void *memset(void *dst, int v, u64 n) {
    char *d = dst;
    for (u64 i = 0; i < n; i++) d[i] = (char)v;
    return dst;
}
void *memmove(void *dst, const void *src, u64 n) {
    char *d = dst;
    const char *s = src;
    if (d < s) {
        for (u64 i = 0; i < n; i++) d[i] = s[i];
    } else {
        for (u64 i = n; i > 0; i--) d[i - 1] = s[i - 1];
    }
    return dst;
}

static u64 slen(const char *s) {
    u64 n = 0;
    while (s[n]) n++;
    return n;
}
static void puts1(const char *s) { sys3(SYS_write, 1, (u64)s, slen(s)); }
static int fail(const char *what) {
    puts1("[fs-elf] FAIL: ");
    puts1(what);
    puts1("\n");
    return 1;
}
static int eq(const char *a, const char *b, u64 n) {
    for (u64 i = 0; i < n; i++)
        if (a[i] != b[i]) return 0;
    return 1;
}

struct stat {
    u64 st_dev;
    u64 st_ino;
    u32 st_mode;
    u32 st_nlink;
    u32 st_uid;
    u32 st_gid;
    u64 st_rdev;
    u64 __pad1;
    i64 st_size;
    u32 st_blksize;
    u32 __pad2;
    i64 st_blocks;
    u64 st_atime;
    u64 st_atime_nsec;
    u64 st_mtime;
    u64 st_mtime_nsec;
    u64 st_ctime;
    u64 st_ctime_nsec;
    u32 __unused[2];
};

struct timespec {
    i64 tv_sec;
    i64 tv_nsec;
};

struct linux_dirent64 {
    u64 d_ino;
    i64 d_off;
    u16 d_reclen;
    u8 d_type;
    char d_name[];
};

static int has_entry(const char *buf, i64 len, const char *want) {
    i64 off = 0;
    u64 wlen = slen(want);
    while (off < len) {
        const struct linux_dirent64 *d = (const struct linux_dirent64 *)(buf + off);
        if (d->d_reclen == 0) break;
        if (eq(d->d_name, want, wlen) && d->d_name[wlen] == 0) return 1;
        off += d->d_reclen;
    }
    return 0;
}

static int count_entries(const char *buf, i64 len) {
    i64 off = 0;
    int n = 0;
    while (off < len) {
        const struct linux_dirent64 *d = (const struct linux_dirent64 *)(buf + off);
        if (d->d_reclen == 0) break;
        n++;
        off += d->d_reclen;
    }
    return n;
}

int linux_main(void) {
    puts1("[fs-elf] Linux filesystem syscall fixture\n");
    struct stat st;
    char buf[256];
    i64 r;

    /* mkdirat + EEXIST */
    if (sys3(SYS_mkdirat, AT_FDCWD, (u64)"/tmp/fsdir", 0755) != 0) return fail("mkdirat /tmp/fsdir");
    if (sys3(SYS_mkdirat, AT_FDCWD, (u64)"/tmp/fsdir", 0755) != EEXIST) return fail("mkdirat EEXIST");
    puts1("[fs-elf] mkdirat ok\n");

    /* create + write + close */
    i64 fd = sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt",
                  O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 3) return fail("openat create");
    if (sys3(SYS_write, (u64)fd, (u64)"hello fs\n", 9) != 9) return fail("write create");
    if (sys1(SYS_close, (u64)fd) != 0) return fail("close create");

    /* O_EXCL on existing -> EEXIST */
    r = sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt",
             O_WRONLY | O_CREAT | O_EXCL, 0644);
    if (r != EEXIST) return fail("openat O_EXCL");

    /* read + lseek + fstat + newfstatat */
    fd = sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt", O_RDONLY, 0);
    if (fd < 3) return fail("openat read");
    r = sys3(SYS_read, (u64)fd, (u64)buf, sizeof buf);
    if (r != 9 || !eq(buf, "hello fs\n", 9)) return fail("read back");
    if (sys3(SYS_fstat, (u64)fd, (u64)&st, 0) != 0 || st.st_size != 9) return fail("fstat size");
    if (sys3(SYS_lseek, (u64)fd, 6, 0) != 6) return fail("lseek SEEK_SET");
    r = sys3(SYS_read, (u64)fd, (u64)buf, 2);
    if (r != 2 || !eq(buf, "fs", 2)) return fail("read after lseek");
    if (sys3(SYS_lseek, (u64)fd, (u64)-3, 2) != 6) return fail("lseek SEEK_END");
    if (sys1(SYS_close, (u64)fd) != 0) return fail("close read");
    if (sys4(SYS_newfstatat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt", (u64)&st, 0) != 0 ||
        st.st_size != 9)
        return fail("newfstatat file");
    if (sys4(SYS_newfstatat, AT_FDCWD, (u64)"/tmp/fsdir/nope", (u64)&st, 0) != ENOENT)
        return fail("newfstatat ENOENT");
    puts1("[fs-elf] openat/read/lseek/fstat/newfstatat ok\n");

    /* O_APPEND + ftruncate */
    fd = sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt", O_RDWR | O_APPEND, 0);
    if (fd < 3) return fail("openat append");
    if (sys3(SYS_write, (u64)fd, (u64)"more", 4) != 4) return fail("append write");
    if (sys2(SYS_ftruncate, (u64)fd, 5) != 0) return fail("ftruncate");
    if (sys3(SYS_lseek, (u64)fd, 0, 0) != 0) return fail("lseek 0");
    r = sys3(SYS_read, (u64)fd, (u64)buf, sizeof buf);
    if (r != 5 || !eq(buf, "hello", 5)) return fail("read truncated");
    if (sys1(SYS_close, (u64)fd) != 0) return fail("close append");
    puts1("[fs-elf] O_APPEND+ftruncate ok\n");

    /* openat dir + getdents64 */
    fd = sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir", O_RDONLY | O_DIRECTORY, 0);
    if (fd < 3) return fail("openat dir");
    r = sys3(SYS_getdents64, (u64)fd, (u64)buf, sizeof buf);
    if (r <= 0) return fail("getdents64");
    if (count_entries(buf, r) != 3 || !has_entry(buf, r, ".") ||
        !has_entry(buf, r, "..") || !has_entry(buf, r, "file.txt"))
        return fail("getdents64 entries");
    if (sys1(SYS_close, (u64)fd) != 0) return fail("close dir");
    if (sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt", O_RDONLY | O_DIRECTORY, 0) != ENOTDIR)
        return fail("openat O_DIRECTORY on file");
    if (sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/missing", O_RDONLY, 0) != ENOENT)
        return fail("openat ENOENT");
    if (sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/missing", O_RDONLY | O_DIRECTORY, 0) != ENOENT)
        return fail("openat dir ENOENT");
    puts1("[fs-elf] openat dir + getdents64 ok\n");

    /* renameat + faccessat */
    if (sys4(SYS_renameat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt",
             AT_FDCWD, (u64)"/tmp/fsdir/moved.txt") != 0)
        return fail("renameat");
    if (sys3(SYS_faccessat, AT_FDCWD, (u64)"/tmp/fsdir/file.txt", 0) != ENOENT)
        return fail("faccessat old path");
    if (sys3(SYS_faccessat, AT_FDCWD, (u64)"/tmp/fsdir/moved.txt", 0) != 0)
        return fail("faccessat new path");
    puts1("[fs-elf] renameat + faccessat ok\n");

    /* pipe2 + dup + fcntl + lseek ESPIPE + dup3 EINVAL */
    u32 pfds[2];
    if (sys2(SYS_pipe2, (u64)pfds, 0) != 0) return fail("pipe2");
    if (sys3(SYS_write, (u64)pfds[1], (u64)"pipe!", 5) != 5) return fail("pipe write");
    r = sys3(SYS_read, (u64)pfds[0], (u64)buf, sizeof buf);
    if (r != 5 || !eq(buf, "pipe!", 5)) return fail("pipe read");
    if (sys3(SYS_fcntl, (u64)pfds[0], 1, 0) != 0) return fail("fcntl F_GETFD");
    i64 pfd2 = sys1(SYS_dup, (u64)pfds[1]);
    if (pfd2 < 3) return fail("dup");
    if (sys3(SYS_write, (u64)pfd2, (u64)"ok", 2) != 2) return fail("dup write");
    r = sys3(SYS_read, (u64)pfds[0], (u64)buf, sizeof buf);
    if (r != 2 || !eq(buf, "ok", 2)) return fail("pipe read after dup");
    if (sys3(SYS_lseek, (u64)pfds[0], 0, 0) != ESPIPE) return fail("pipe lseek ESPIPE");
    if (sys2(SYS_dup3, (u64)pfds[0], (u64)pfds[0]) != EINVAL) return fail("dup3 same fd EINVAL");
    sys1(SYS_close, (u64)pfds[0]);
    sys1(SYS_close, (u64)pfds[1]);
    sys1(SYS_close, (u64)pfd2);
    puts1("[fs-elf] pipe2/dup/dup3/fcntl ok\n");

    /* nested dir + unlinkat semantics */
    if (sys3(SYS_mkdirat, AT_FDCWD, (u64)"/tmp/fsdir/sub", 0755) != 0) return fail("mkdirat sub");
    i64 nfd = sys4(SYS_openat, AT_FDCWD, (u64)"/tmp/fsdir/sub/inner.txt",
                   O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (nfd < 3) return fail("openat nested");
    sys1(SYS_close, (u64)nfd);
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir/sub", 0) != EISDIR)
        return fail("unlinkat dir without AT_REMOVEDIR");
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir", AT_REMOVEDIR) != ENOTEMPTY)
        return fail("unlinkat non-empty ENOTEMPTY");
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir/sub/inner.txt", 0) != 0)
        return fail("unlinkat nested file");
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir/sub", AT_REMOVEDIR) != 0)
        return fail("unlinkat sub rmdir");
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir/moved.txt", 0) != 0)
        return fail("unlinkat moved.txt");
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir/moved.txt", 0) != ENOENT)
        return fail("unlinkat missing ENOENT");
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir", AT_REMOVEDIR) != 0)
        return fail("unlinkat fsdir rmdir");
    if (sys3(SYS_unlinkat, AT_FDCWD, (u64)"/tmp/fsdir", AT_REMOVEDIR) != ENOENT)
        return fail("unlinkat fsdir gone ENOENT");
    puts1("[fs-elf] nested dir + unlinkat ok\n");

    /* nanosleep */
    struct timespec ts = {0, 5000000};
    if (sys2(SYS_nanosleep, (u64)&ts, 0) != 0) return fail("nanosleep");
    puts1("[fs-elf] nanosleep ok\n");

    puts1("[fs-elf] all checks passed, exit_group(9)\n");
    return 9;
}

__asm__(
    ".globl _start\n"
    ".type _start, %function\n"
    "_start:\n"
    "  mov x0, sp\n"
    "  bl linux_main\n"
    "  mov x8, #94\n" /* exit_group */
    "  svc #0\n"
    "1: b 1b\n");
