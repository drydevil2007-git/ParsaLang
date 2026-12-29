/*
 * hello_dyn.c — dynamically linked Linux aarch64 program for
 * ParsaOS M25. Unlike hello.c (M18, static PIE) this one has a
 * PT_INTERP (/lib/ld-linux-aarch64.so.1, named but not shipped —
 * the ParsaOS kernel acts as the dynamic linker) and DT_NEEDED
 * libparsa.so, seeded at /lib/libparsa.so; libparsa in turn needs
 * libparsa-base.so from /usr/lib. Seeded as /hello-dyn.elf;
 * `run /hello-dyn.elf` in the shell loads the whole chain.
 *
 * Checks, one "[hello-dyn] ..." line each: AT_BASE/AT_PHDR/
 * AT_ENTRY auxv, PLT calls into the library (JUMP_SLOT), exported
 * data via GOT (GLOB_DAT), function/data addresses in initialized
 * pointers (ABS64), the library constructor having run, library
 * BSS counter, TLS three ways (own local-exec variable, library
 * initial-exec variable read/written from here and from inside the
 * library, global-dynamic variable), and a write syscall. Exit
 * code 9 via exit_group when everything passes, 1 on failure.
 * Freestanding: raw Linux syscalls, no libc.
 */

typedef unsigned long u64;
typedef long i64;
typedef unsigned int u32;

#define SYS_write 64
#define SYS_exit_group 94

static i64 sys3(u64 nr, u64 a, u64 b, u64 c) {
    register u64 x8 __asm__("x8") = nr;
    register u64 x0 __asm__("x0") = a;
    register u64 x1 __asm__("x1") = b;
    register u64 x2 __asm__("x2") = c;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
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
    puts1("[hello-dyn] FAIL: ");
    puts1(what);
    puts1("\n");
    return 1;
}

/* From libparsa.so (and, transitively, libparsa-base.so). */
extern int parsa_add(int a, int b);
extern int parsa_bump(void);
extern int parsa_init_flag(void);
extern int parsa_deref(void);
extern int parsa_tls_get(void);
extern void parsa_tls_set(int v);
extern int parsa_gd_get(void);
extern int parsa_base_tls_value(void);
extern int parsa_value;
extern __thread int parsa_tls;
__attribute__((tls_model("global-dynamic"))) extern __thread int parsa_gd_tls;

/* Own TLS variable: local-exec in the main executable, so its
 * offset from TPIDR_EL0 is baked in at link time (16 on aarch64:
 * the TCB gap) and the loader's TLS layout must match. */
__thread int own_tls = 99;
__thread int own_tls_bss; /* TLS BSS: zero-filled tail of PT_TLS */

/* Initialized pointers to library symbols: R_AARCH64_ABS64.
 * volatile so the checks below really load through them. */
static int (*volatile add_ptr)(int, int) = parsa_add;
static int *volatile value_ptr = &parsa_value;

static volatile int main_ctor_flag;
__attribute__((constructor, used)) static void main_init(void) {
    main_ctor_flag = 7;
}

int linux_main(u64 *sp) {
    u64 argc = sp[0];
    char **argv = (char **)(sp + 1);
    char **envp = argv + argc + 1;
    u64 *auxv = (u64 *)envp;
    while (*auxv) auxv++;
    auxv++;

    puts1("[hello-dyn] Hello from a dynamically linked ELF on ParsaOS!\n");
    puts1("[hello-dyn] argc=");
    put_u64(argc);
    puts1(" argv[0]=");
    puts1(argc > 0 ? argv[0] : "(none)");
    puts1("\n");
    if (argc < 1 || !argv[0] || argv[0][0] != '/') return fail("argv");

    u64 at_base = 0, at_phdr = 0, at_entry = 0, at_pagesz = 0;
    for (u64 *a = auxv; a[0] != 0; a += 2) {
        if (a[0] == 3) at_phdr = a[1];   /* AT_PHDR */
        if (a[0] == 6) at_pagesz = a[1]; /* AT_PAGESZ */
        if (a[0] == 7) at_base = a[1];   /* AT_BASE */
        if (a[0] == 9) at_entry = a[1];  /* AT_ENTRY */
    }
    /* AT_PHDR must point at our own program headers: first word of
     * the first phdr is a PT_* type, small. AT_ENTRY is _start. */
    if (!at_base || !at_phdr || !at_entry || at_pagesz != 4096)
        return fail("auxv AT_BASE/AT_PHDR/AT_ENTRY");
    if (*(u32 *)at_phdr > 16) return fail("AT_PHDR does not point at phdrs");
    puts1("[hello-dyn] auxv AT_BASE/AT_PHDR/AT_ENTRY ok\n");

    if (main_ctor_flag != 7) return fail("main constructor did not run");
    if (parsa_init_flag() != 1001) return fail("lib constructor/dependency");
    puts1("[hello-dyn] constructors ok (lib init via libparsa-base)\n");

    if (parsa_add(20, 22) != 42) return fail("parsa_add via PLT");
    if (add_ptr(1, 2) != 3) return fail("parsa_add via ABS64 pointer");
    puts1("[hello-dyn] PLT call + ABS64 function pointer ok\n");

    if (parsa_value != 42 || *value_ptr != 42 || parsa_deref() != 42)
        return fail("exported data / RELATIVE in lib");
    parsa_value = 43;
    if (*value_ptr != 43 || parsa_deref() != 43)
        return fail("exported data is not shared with lib");
    puts1("[hello-dyn] exported data (GLOB_DAT) shared ok\n");

    if (parsa_bump() != 1 || parsa_bump() != 2) return fail("lib BSS counter");
    puts1("[hello-dyn] lib BSS counter ok\n");

    if (own_tls != 99 || own_tls_bss != 0) return fail("own TLS init/BSS");
    own_tls = 100;
    if (own_tls != 100) return fail("own TLS write");
    if (parsa_tls != 1234 || parsa_tls_get() != 1234)
        return fail("lib TLS initial value");
    parsa_tls = 4321;
    if (parsa_tls_get() != 4321) return fail("lib TLS write not shared");
    parsa_tls_set(1235);
    if (parsa_tls != 1235) return fail("lib TLS set not visible here");
    if (parsa_gd_tls != 555 || parsa_gd_get() != 555)
        return fail("global-dynamic TLS");
    if (parsa_base_tls_value() != 77) return fail("base lib TLS");
    puts1("[hello-dyn] TLS ok (local-exec + initial-exec + global-dynamic)\n");

    puts1("[hello-dyn] all checks passed, exit_group(9)\n");
    return 9;
}

/* Entry: Linux puts argc/argv/envp/auxv on the stack; pass sp to
 * linux_main, then exit_group with its return value. The kernel
 * loader trampoline runs the constructors before jumping here. */
__asm__(
    ".globl _start\n"
    ".type _start, %function\n"
    "_start:\n"
    "  mov x0, sp\n"
    "  bl linux_main\n"
    "  mov x8, #94\n" /* exit_group */
    "  svc #0\n"
    "1: b 1b\n");
