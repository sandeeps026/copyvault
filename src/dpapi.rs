//! Native Windows DPAPI encryption (user-bound at rest) + lightweight base64 codec.

use std::ptr;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const DPAPI_PREFIX: &str = "dpapi:";

pub fn encrypt_string(plaintext: &str) -> Option<String> {
    let bytes = plaintext.as_bytes();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let encoded = format!("{DPAPI_PREFIX}{}", b64_encode(slice));
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Some(encoded)
}

pub fn decrypt_string(stored: &str) -> Option<String> {
    let b64 = stored.strip_prefix(DPAPI_PREFIX)?;
    let raw = b64_decode(b64)?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let s = String::from_utf8(slice.to_vec()).ok();
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    s
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut buf = [0u8; 4];
    let mut len = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        buf[len] = b;
        len += 1;
        if len == 4 {
            let v = |c: u8| -> Option<u32> {
                match c {
                    b'A'..=b'Z' => Some((c - b'A') as u32),
                    b'a'..=b'z' => Some((c - b'a' + 26) as u32),
                    b'0'..=b'9' => Some((c - b'0' + 52) as u32),
                    b'+' => Some(62),
                    b'/' => Some(63),
                    b'=' => Some(0),
                    _ => None,
                }
            };
            let n = (v(buf[0])? << 18) | (v(buf[1])? << 12) | (v(buf[2])? << 6) | v(buf[3])?;
            out.push(((n >> 16) & 0xFF) as u8);
            if buf[2] != b'=' {
                out.push(((n >> 8) & 0xFF) as u8);
            }
            if buf[3] != b'=' {
                out.push((n & 0xFF) as u8);
            }
            len = 0;
        }
    }
    if len != 0 {
        return None;
    }
    Some(out)
}
