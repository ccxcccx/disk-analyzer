/*
 * woa_shim.c —— 兼容旧版 Windows 的链接期符号补丁。
 *
 * 背景：部分 Windows 10（如 19045 的某些版本）的 kernel32.dll 不导出
 * WaitOnAddress / WakeByAddressAll / WakeByAddressSingle，而 Rust 的 GNU 版
 * 标准库把这三个符号的导入项指向 KERNEL32.dll。结果是任何 Rust 程序（包括
 * cargo 的 build script）一启动就报 0xc0000139 STATUS_ENTRYPOINT_NOT_FOUND。
 *
 * 做法：不重定义导入符号（会与 MinGW 的 libkernel32.a 冲突），而是配合链接器
 * 的 --wrap 机制：链接器把对 WaitOnAddress 的引用改指向 __wrap_WaitOnAddress，
 * 这里再从 kernelbase.dll 取真实函数指针转发。kernelbase.dll 自 Vista 起一直
 * 存在，因此转发在所有目标系统上都可用。
 *
 * 编译后通过 RUSTFLAGS 的 -C link-arg 传给链接器，作用于所有链接产物
 * （主程序与 build script）。仅在 Windows 平台编译。
 */

#ifdef _WIN32

#include <windows.h>

typedef BOOL(WINAPI *wait_on_address_fn)(volatile VOID *, PVOID, SIZE_T, DWORD);
typedef VOID(WINAPI *wake_fn)(PVOID);

static void *resolve(const char *name) {
    HMODULE kb = GetModuleHandleA("kernelbase.dll");
    if (kb == NULL) {
        return NULL;
    }
    return (void *)GetProcAddress(kb, name);
}

BOOL WINAPI __wrap_WaitOnAddress(volatile VOID *address, PVOID compare, SIZE_T size,
                                 DWORD milliseconds) {
    static wait_on_address_fn fn = NULL;
    static int tried = 0;
    if (!tried) {
        fn = (wait_on_address_fn)resolve("WaitOnAddress");
        tried = 1;
    }
    if (fn != NULL) {
        return fn(address, compare, size, milliseconds);
    }
    /* 找不到时让出 CPU 并报告“已被唤醒”，语义上安全。 */
    SwitchToThread();
    return TRUE;
}

VOID WINAPI __wrap_WakeByAddressSingle(PVOID address) {
    static wake_fn fn = NULL;
    static int tried = 0;
    if (!tried) {
        fn = (wake_fn)resolve("WakeByAddressSingle");
        tried = 1;
    }
    if (fn != NULL) {
        fn(address);
    }
}

VOID WINAPI __wrap_WakeByAddressAll(PVOID address) {
    static wake_fn fn = NULL;
    static int tried = 0;
    if (!tried) {
        fn = (wake_fn)resolve("WakeByAddressAll");
        tried = 1;
    }
    if (fn != NULL) {
        fn(address);
    }
}

#endif /* _WIN32 */
