/*
 * libparsa.c — shared library for the M25 dynamic-linking fixture,
 * seeded into ramfs as /lib/libparsa.so. It depends on
 * libparsa-base.so (transitive DT_NEEDED, found via /usr/lib) and
 * exercises the kernel dynamic linker from the library side:
 *   - exported functions (JUMP_SLOT from the program, and from here
 *     into libparsa-base),
 *   - exported data (GLOB_DAT from the program),
 *   - an internal pointer initializer (R_AARCH64_RELATIVE),
 *   - a constructor in .init_array (run by the loader trampoline,
 *     after its dependency's constructors),
 *   - TLS variables: initial-exec (TPREL64 from the program,
 *     TLSDESC from inside this library with clang's default
 *     descriptor dialect) and global-dynamic (DTPMOD/DTPREL or
 *     TLSDESC, resolved against the static TLS block).
 * Freestanding: no libc.
 */

extern int parsa_base_add(int x);
extern int parsa_base_tls_get(void);

__thread int parsa_tls = 1234;
__attribute__((tls_model("global-dynamic"))) __thread int parsa_gd_tls = 555;

int parsa_value = 42;

static int counter;                /* BSS: must start zeroed */
static int *value_ptr = &parsa_value; /* R_AARCH64_RELATIVE */
static int init_flag;

__attribute__((constructor)) static void parsa_init(void) {
    /* 1001 proves the dependency was relocated and callable. */
    init_flag = parsa_base_add(1);
}

int parsa_add(int a, int b) {
    /* parsa_base_add(0) == 1000; cancel it back out. */
    return a + b + parsa_base_add(0) - 1000;
}
int parsa_bump(void) { return ++counter; }
int parsa_init_flag(void) { return init_flag; }
int parsa_deref(void) { return *value_ptr; }
int parsa_tls_get(void) { return parsa_tls; }
void parsa_tls_set(int v) { parsa_tls = v; }
int parsa_gd_get(void) { return parsa_gd_tls; }
int parsa_base_tls_value(void) { return parsa_base_tls_get(); }
