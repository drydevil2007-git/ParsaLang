/*
 * hello.c — a tiny static Linux aarch64 program for ParsaOS M18.
 *
 * Freestanding (no libc): raw Linux syscalls via svc, x8 = number.
 * Built as a static PIE (ET_DYN) by tools/build_hello_elf.sh and
 * seeded into ramfs as /hello.elf; `run /hello.elf [args...]` in the
 * ParsaOS shell loads it under the Linux compatibility profile.
 *
 * It exercises the M18 syscall surface end to end and prints one
 * "[hello-elf] ..." line per check: write, argc/argv/envp/auxv on
 * the initial stack, uname, getpid, brk (grow + use), anonymous
 * mmap/munmap, read on stdin (EOF: no input attached), fstat,
 * close of a bad fd (-EBADF), an unknown syscall (-ENOSYS), a
 * zeroed BSS page and an initialized data word. Exit code 7 via
 * exit_group when everything passes, 1 on the first failure.
 */

typedef unsigned long u64;
typedef long i64;
typedef unsigned int u32;

#define SYS_read 63
#define SYS_write 64
#define SYS_close 57
#define SYS_openat 56
#define SYS_fstat 80
#define SYS_exit_group 94
#define SYS_uname 160
#define SYS_getpid 172
#define SYS_brk 214
#define SYS_munmap 215
#define SYS_mmap 222

static i64 sys1(u64 nr, u64 a) {
    register u64 x8 __asm__("x8") = nr;
    register u64 x0 __asm__("x0") = a;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8) : "memory");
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
static i64 sys6(u64 nr, u64 a, u64 b, u64 c, u64 d, u64 e, u64 f) {
    register u64 x8 __asm__("x8") = nr;
    register u64 x0 __asm__("x0") = a;
    register u64 x1 __asm__("x1") = b;
    register u64 x2 __asm__("x2") = c;
    register u64 x3 __asm__("x3") = d;
    register u64 x4 __asm__("x4") = e;
    register u64 x5 __asm__("x5") = f;
    __asm__ volatile("svc #0"
                     : "+r"(x0)
                     : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5)
                     : "memory");
    return (i64)x0;
}

/* The compiler may emit calls to these even freestanding. */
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
static void put_u64(u64 v) {
    char buf[24];
    int i = 0;
    if (v == 0) buf[i++] = '0';
    char rev[24];
    int j = 0;
    while (v) {
        rev[j++] = (char)('0' + v % 10);
        v /= 10;
    }
    while (j) buf[i++] = rev[--j];
    sys3(SYS_write, 1, (u64)buf, (u64)i);
}
static int fail(const char *what) {
    puts1("[hello-elf] FAIL: ");
    puts1(what);
    puts1("\n");
    return 1;
}

/* Initialized data (RW segment) + BSS (zero-filled tail). */
static u64 data_word = 42;
/* Pointer initializer: forces an R_AARCH64_RELATIVE relocation in
 * the PIE, so the loader's relocation pass is exercised too. */
static u64 *volatile data_ptr = &data_word;
static char bss_page[4096];

struct utsname {
    char sysname[65];
    char nodename[65];
    char release[65];
    char version[65];
    char machine[65];
    char domainname[65];
};

int linux_main(u64 *sp) {
    u64 argc = sp[0];
    char **argv = (char **)(sp + 1);
    char **envp = argv + argc + 1;
    /* auxv follows the NULL-terminated envp array. */
    u64 *auxv = (u64 *)envp;
    while (*auxv) auxv++;
    auxv++;

    puts1("[hello-elf] Hello from a Linux ELF on ParsaOS!\n");

    puts1("[hello-elf] argc=");
    put_u64(argc);
    puts1(" argv[0]=");
    puts1(argc > 0 ? argv[0] : "(none)");
    if (argc > 1) {
        puts1(" argv[1]=");
        puts1(argv[1]);
    }
    puts1("\n");
    if (argc < 1 || !argv[0] || argv[0][0] != '/') return fail("argv");

    int have_env = envp[0] != 0;
    u64 pagesz = 0, entry = 0, random_ptr = 0;
    for (u64 *a = auxv; a[0] != 0; a += 2) {
        if (a[0] == 6) pagesz = a[1];       /* AT_PAGESZ */
        if (a[0] == 9) entry = a[1];        /* AT_ENTRY */
        if (a[0] == 25) random_ptr = a[1];  /* AT_RANDOM */
    }
    puts1("[hello-elf] envp=");
    puts1(have_env ? envp[0] : "(empty)");
    puts1(" AT_PAGESZ=");
    put_u64(pagesz);
    puts1("\n");
    if (!have_env || pagesz != 4096 || entry == 0 || random_ptr == 0)
        return fail("envp/auxv");

    struct utsname uts;
    if (sys1(SYS_uname, (u64)&uts) != 0) return fail("uname");
    puts1("[hello-elf] uname: ");
    puts1(uts.sysname);
    puts1(" ");
    puts1(uts.nodename);
    puts1(" ");
    puts1(uts.machine);
    puts1("\n");

    i64 pid = sys1(SYS_getpid, 0);
    puts1("[hello-elf] getpid=");
    put_u64((u64)pid);
    puts1("\n");
    if (pid <= 0) return fail("getpid");

    if (data_word != 42 || *data_ptr != 42) return fail("data segment/reloc");
    for (int i = 0; i < 4096; i++)
        if (bss_page[i] != 0) return fail("bss not zero");
    bss_page[0] = 'B';
    bss_page[4095] = 'S';
    puts1("[hello-elf] data+bss ok\n");

    /* brk: query, grow by one page, use it. */
    i64 brk0 = sys1(SYS_brk, 0);
    if (brk0 <= 0) return fail("brk query");
    i64 brk1 = sys1(SYS_brk, (u64)brk0 + 4096);
    if (brk1 != brk0 + 4096) return fail("brk grow");
    char *heap = (char *)brk0;
    heap[0] = 'h';
    heap[4095] = 'p';
    if (heap[0] != 'h' || heap[4095] != 'p') return fail("brk memory");
    puts1("[hello-elf] brk ok\n");

    /* Anonymous mmap, write a pattern, munmap. */
    i64 map = sys6(SYS_mmap, 0, 8192, 3 /*PROT_READ|PROT_WRITE*/,
                   0x22 /*MAP_PRIVATE|MAP_ANONYMOUS*/, (u64)-1, 0);
    if (map <= 0) return fail("mmap");
    char *m = (char *)map;
    for (int i = 0; i < 8192; i++) m[i] = (char)(i & 0x5a);
    for (int i = 0; i < 8192; i++)
        if (m[i] != (char)(i & 0x5a)) return fail("mmap memory");
    if (sys3(SYS_munmap, (u64)map, 8192, 0) != 0) return fail("munmap");
    puts1("[hello-elf] mmap+munmap ok\n");

    /* stdin has nothing attached: read must report EOF (0). */
    char buf[16];
    i64 n = sys3(SYS_read, 0, (u64)buf, sizeof buf);
    if (n != 0) return fail("read stdin not EOF");
    puts1("[hello-elf] read stdin: EOF\n");

    /* fstat(1) succeeds; close(999) is -EBADF; unknown is -ENOSYS. */
    char statbuf[128];
    if (sys3(SYS_fstat, 1, (u64)statbuf, 0) != 0) return fail("fstat");
    puts1("[hello-elf] fstat stdout ok\n");
    if (sys1(SYS_close, 999) != -9) return fail("close bad fd");
    if (sys1(9999, 0) != -38) return fail("unknown syscall not -ENOSYS");
    puts1("[hello-elf] -EBADF/-ENOSYS ok\n");

    /* openat + read a ramfs file through the Linux profile. */
    i64 fd = sys3(SYS_openat, (u64)-100 /*AT_FDCWD*/, (u64)"/welcome.txt", 0);
    if (fd < 3) return fail("openat /welcome.txt");
    char wbuf[8];
    n = sys3(SYS_read, (u64)fd, (u64)wbuf, 7);
    if (n != 7 || wbuf[0] != 'W' || wbuf[6] != 'e') return fail("read /welcome.txt");
    if (sys1(SYS_close, (u64)fd) != 0) return fail("close file");
    puts1("[hello-elf] openat+read /welcome.txt ok\n");

    puts1("[hello-elf] all checks passed, exit_group(7)\n");
    return 7;
}

/* Entry: Linux puts argc/argv/envp/auxv on the stack; pass sp to
 * linux_main, then exit_group with its return value. */
__asm__(
    ".globl _start\n"
    ".type _start, %function\n"
    "_start:\n"
    "  mov x0, sp\n"
    "  bl linux_main\n"
    "  mov x8, #94\n" /* exit_group */
    "  svc #0\n"
    "1: b 1b\n");
