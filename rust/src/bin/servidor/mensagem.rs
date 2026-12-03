//! Mensagem de erro em janela, para quando o servidor é aberto sem console.
use std::ffi::OsStr;

use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

use super::windows::wide;

pub(super) fn erro(texto: &str) {
    let titulo = wide(OsStr::new("Baiacu NFS-e Server"));
    let texto = wide(OsStr::new(texto));
    // SAFETY: os textos terminam em NUL e vivem até o retorno da chamada.
    unsafe { MessageBoxW(std::ptr::null_mut(), texto.as_ptr(), titulo.as_ptr(), MB_OK | MB_ICONERROR) };
}
