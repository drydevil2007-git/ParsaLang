/* A real compiled Win32 PE (zig cc / mingw-w64 headers) with no CRT:
   only kernel32/user32 imports, custom entry point. */
#include <windows.h>

static DWORD slen(const char *s) { DWORD n = 0; while (s[n]) n++; return n; }
static void out(const char *s) {
    DWORD w = 0;
    WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), s, slen(s), &w, 0);
}
static void out_num(DWORD v) {
    char b[16]; int i = 0; char r[16]; int j = 0;
    if (!v) b[i++] = '0';
    while (v) { r[j++] = (char)('0' + v % 10); v /= 10; }
    while (j) b[i++] = r[--j];
    WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), b, (DWORD)i, 0, 0);
}

static LRESULT CALLBACK WndProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    if (msg == WM_CHAR) {
        out("[realwin] WndProc WM_CHAR\n");
        if (wp == '\r') PostQuitMessage(0);
        return 119;
    }
    if (msg == WM_DESTROY) { PostQuitMessage(0); return 0; }
    return DefWindowProcA(hwnd, msg, wp, lp);
}

void entry(void) {
    out("[realwin] Hello from a real compiled Win32 PE!\n");
    out("[realwin] pid="); out_num(GetCurrentProcessId()); out("\n");
    char *mem = (char *)VirtualAlloc(0, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (mem) { mem[0] = 'A'; mem[4095] = 'Z'; out("[realwin] VirtualAlloc ok\n"); }
    else out("[realwin] VirtualAlloc failed\n");
    HANDLE heap = GetProcessHeap();
    char *hm = (char *)HeapAlloc(heap, HEAP_ZERO_MEMORY, 128);
    if (hm) { hm[0] = 'H'; out("[realwin] HeapAlloc ok\n"); }
    else out("[realwin] HeapAlloc failed\n");
    HANDLE f = CreateFileA("realwin.txt", GENERIC_WRITE, 0, 0, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, 0);
    if (f != INVALID_HANDLE_VALUE) {
        DWORD w = 0;
        WriteFile(f, "compiled win32 file\n", 20, &w, 0);
        CloseHandle(f);
        out("[realwin] file write ok\n");
    } else out("[realwin] CreateFileA failed\n");
    HINSTANCE hi = GetModuleHandleA(0);
    out("[realwin] GetModuleHandleA="); out_num((DWORD)(unsigned long long)hi); out("\n");
    HKEY hk = 0;
    LONG rrc = RegCreateKeyExA(HKEY_CURRENT_USER, "Software\\ParsaOS", 0, 0, 0, KEY_ALL_ACCESS, 0, &hk, 0);
    if (rrc == 0) {
        const char *val = "yes";
        rrc = RegSetValueExA(hk, "Demo", 0, REG_SZ, (const BYTE *)val, 4);
        char rbuf[32];
        DWORD rsz = sizeof(rbuf);
        DWORD rtyp = 0;
        if (rrc == 0) rrc = RegQueryValueExA(hk, "Demo", 0, &rtyp, (BYTE *)rbuf, &rsz);
        RegCloseKey(hk);
        if (rrc == 0 && rtyp == REG_SZ && rsz == 4 && rbuf[0] == 'y' && rbuf[1] == 'e' && rbuf[2] == 's' && rbuf[3] == 0)
            out("[realwin] Registry ok\n");
        else out("[realwin] Registry FAILED\n");
    } else out("[realwin] Registry create FAILED\n");
    HMODULE hd = LoadLibraryA("realwin_dll.dll");
    if (hd) {
        typedef DWORD (*fn0)(void);
        typedef DWORD (*fn2)(DWORD, DWORD);
        fn0 vfn = (fn0)(unsigned long long)GetProcAddress(hd, "real_dll_value");
        fn2 afn = (fn2)(unsigned long long)GetProcAddress(hd, "real_dll_add");
        if (vfn && afn) {
            DWORD v = vfn();
            DWORD s = afn(2, 3);
            out("[realwin] DLL value="); out_num(v); out(" add="); out_num(s); out("\n");
            if (v == 0x5A && s == 5) out("[realwin] real DLL ok\n");
            else out("[realwin] real DLL FAILED\n");
        } else out("[realwin] GetProcAddress FAILED\n");
    } else out("[realwin] LoadLibraryA FAILED\n");
    WNDCLASSEXA wc;
    for (unsigned i = 0; i < sizeof(wc); i++) ((char *)&wc)[i] = 0;
    wc.cbSize = sizeof(wc);
    wc.lpfnWndProc = WndProc;
    wc.hInstance = hi;
    wc.lpszClassName = "RealWinClass";
    ATOM a = RegisterClassExA(&wc);
    out("[realwin] RegisterClassExA="); out_num(a); out("\n");
    HWND hw = CreateWindowExA(0, "RealWinClass", "RealWin Demo", WS_OVERLAPPEDWINDOW,
                              100, 100, 420, 220, 0, 0, hi, 0);
    out("[realwin] CreateWindowExA hwnd="); out_num((DWORD)(unsigned long long)hw); out("\n");
    if (!hw) { ExitProcess(2); }
    ShowWindow(hw, SW_SHOW);
    UpdateWindow(hw);
    HDC dc = GetDC(hw);
    TextOutA(dc, 10, 10, "Hello from compiled C", 21);
    ReleaseDC(hw, dc);
    MSG msg;
    while (GetMessageA(&msg, 0, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageA(&msg);
    }
    out("[realwin] message loop done, exit 7\n");
    ExitProcess(7);
}
