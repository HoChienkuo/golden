use std::borrow::Cow;

pub(super) fn decode(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => return Cow::Borrowed(text),
        Err(err) if bytes.len() > super::MAX_OUTPUT_BYTES && err.error_len().is_none() => {
            return String::from_utf8_lossy(&bytes[..err.valid_up_to()]);
        }
        _ => {}
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Globalization::GetOEMCP, System::Console::GetConsoleOutputCP};
        // SAFETY: Both functions query the OS without pointer arguments.
        let cp = unsafe { GetConsoleOutputCP() };
        let oem = unsafe { GetOEMCP() };
        for page in [cp, oem] {
            if page != 0
                && page != 65001
                && let Some(text) = decode_page(bytes, page)
            {
                return Cow::Owned(text);
            }
        }
    }
    String::from_utf8_lossy(bytes)
}

#[cfg(windows)]
pub(super) fn decode_page(bytes: &[u8], page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};
    let len = i32::try_from(bytes.len()).ok()?;
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: Separate input and output buffers are valid for len bytes and len UTF-16 units.
    let n = unsafe {
        MultiByteToWideChar(
            page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            len,
        )
    };
    (n > 0).then(|| String::from_utf16_lossy(&wide[..n as usize]))
}
