"""Apply protected Windows DACLs to connector-owned files and directories."""

from __future__ import annotations

import ctypes
import sys
from ctypes import wintypes
from pathlib import Path


def restrict_to_current_user(path: Path, *, directory: bool = False) -> None:
    """Allow only the current Windows user and SYSTEM to access this object.

    Protect the DACL from parent inheritance. Directory rules also protect
    newly created children, including SQLite journals and temporary files.
    """
    if sys.platform != "win32":
        raise ValueError("Windows DACLs require Windows")

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    security = ctypes.WinDLL("advapi32", use_last_error=True)

    token_information = security.GetTokenInformation
    token_information.argtypes = [
        wintypes.HANDLE,
        ctypes.c_int,
        wintypes.LPVOID,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    ]
    token_information.restype = wintypes.BOOL
    # GetCurrentProcessToken's pseudo handle. TokenUser starts with the SID pointer.
    current_token = wintypes.HANDLE(-4)
    size = wintypes.DWORD()
    token_information(current_token, 1, None, 0, ctypes.byref(size))
    if not size.value:
        raise ctypes.WinError(ctypes.get_last_error())
    user = ctypes.create_string_buffer(size.value)
    if not token_information(current_token, 1, user, size, ctypes.byref(size)):
        raise ctypes.WinError(ctypes.get_last_error())
    sid = ctypes.cast(user, ctypes.POINTER(wintypes.LPVOID)).contents

    local_free = kernel.LocalFree
    local_free.argtypes = [wintypes.HLOCAL]
    local_free.restype = wintypes.HLOCAL
    sid_to_string = security.ConvertSidToStringSidW
    sid_to_string.argtypes = [wintypes.LPVOID, ctypes.POINTER(wintypes.LPWSTR)]
    sid_to_string.restype = wintypes.BOOL
    sid_text = wintypes.LPWSTR()
    if not sid_to_string(sid, ctypes.byref(sid_text)):
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        inherit = "OICI" if directory else ""
        sddl = f"D:P(A;{inherit};FA;;;{sid_text.value})(A;{inherit};FA;;;SY)"
    finally:
        local_free(ctypes.cast(sid_text, wintypes.HLOCAL))

    parse_descriptor = security.ConvertStringSecurityDescriptorToSecurityDescriptorW
    parse_descriptor.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.DWORD),
    ]
    parse_descriptor.restype = wintypes.BOOL
    descriptor = wintypes.LPVOID()
    if not parse_descriptor(sddl, 1, ctypes.byref(descriptor), None):
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        set_security = security.SetFileSecurityW
        set_security.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.LPVOID]
        set_security.restype = wintypes.BOOL
        # DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION.
        if not set_security(str(path), 0x80000004, descriptor):
            raise ctypes.WinError(ctypes.get_last_error())
    finally:
        local_free(descriptor)
