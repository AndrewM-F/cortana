use std::{fs::File, os::windows::io::AsRawHandle};

use anyhow::{Result, ensure};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
};

pub(super) fn validate_lock_file(file: &File) -> Result<()> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // The live file handle and writable output buffer remain valid for the call.
    let inspected =
        unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut information) };
    if inspected == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    ensure!(
        information.nNumberOfLinks == 1
            && information.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "native_runtime_lock_not_owned"
    );
    Ok(())
}
