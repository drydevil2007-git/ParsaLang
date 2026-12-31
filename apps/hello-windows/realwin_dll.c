/* A real compiled Win32 DLL (zig cc / mingw-w64 headers, no CRT):
   DllMain runs at load time and the exe calls its exports through
   LoadLibraryA/GetProcAddress. */
#include <windows.h>

static DWORD g_attach_value = 0;
static DWORD slen(const char *s) { DWORD n = 0; while (s[n]) n++; return n; }
static void out(const char *s) {
    DWORD w = 0;
    WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), s, slen(s), &w, 0);
}

BOOL WINAPI DllMain(HINSTANCE h, DWORD reason, LPVOID reserved) {
    (void)h; (void)reserved;
    if (reason == DLL_PROCESS_ATTACH) {
        g_attach_value = 0x5A;
        out("[realdll] DllMain PROCESS_ATTACH\n");
    }
    return TRUE;
}

__declspec(dllexport) DWORD real_dll_value(void) { return g_attach_value; }
__declspec(dllexport) DWORD real_dll_add(DWORD a, DWORD b) { return a + b; }
