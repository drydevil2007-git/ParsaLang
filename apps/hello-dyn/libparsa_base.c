/*
 * libparsa_base.c — bottom of the M25 dynamic-linking fixture chain:
 * hello-dyn.elf -> libparsa.so -> libparsa-base.so (transitive
 * DT_NEEDED). Seeded into ramfs as /usr/lib/libparsa-base.so, so the
 * kernel dynamic linker must search /usr/lib for it. Freestanding:
 * no libc, just exported data/functions and a TLS variable.
 */

__thread int parsa_base_tls = 77;
int parsa_base_value = 1000;

int parsa_base_add(int x) { return x + parsa_base_value; }
int parsa_base_tls_get(void) { return parsa_base_tls; }
