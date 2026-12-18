use super::{CredentialError, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use zeroize::{Zeroize, Zeroizing};

pub(super) struct Backend;

struct Output(CRYPT_INTEGER_BLOB);

impl Drop for Output {
    fn drop(&mut self) {
        let blob = &self.0;
        if !blob.pbData.is_null() {
            unsafe {
                std::slice::from_raw_parts_mut(blob.pbData, blob.cbData as usize).zeroize();
                LocalFree(blob.pbData.cast());
            }
        }
    }
}

fn crypt(bytes: &[u8], protect: bool) -> Result<Zeroizing<Vec<u8>>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| CredentialError::InvalidToken)?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = Output(CRYPT_INTEGER_BLOB::default());
    let ok = unsafe {
        if protect {
            let description: Vec<u16> = "variant1\0".encode_utf16().collect();
            CryptProtectData(
                &input,
                description.as_ptr(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        }
    };
    if ok == 0 || output.0.pbData.is_null() || output.0.cbData == 0 {
        return Err(CredentialError::InvalidToken);
    }
    let data = unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) };
    Ok(Zeroizing::new(data.to_vec()))
}

impl Backend {
    pub(super) fn open(_path: &Path) -> Result<Self> {
        Ok(Self)
    }

    pub(super) fn seal(&self, bytes: &[u8]) -> Result<String> {
        let data = crypt(bytes, true)?;
        Ok(format!("dpapi:{}", STANDARD.encode(data.as_slice())))
    }

    pub(super) fn unseal(&self, token: &str) -> Result<Zeroizing<Vec<u8>>> {
        let token = token
            .strip_prefix("dpapi:")
            .ok_or(CredentialError::InvalidToken)?;
        let data = STANDARD
            .decode(token)
            .map_err(|_| CredentialError::InvalidToken)?;
        crypt(&data, false)
    }
}
