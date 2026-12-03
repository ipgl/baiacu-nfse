//! Abre o painel do servidor. O painel precisa dos direitos de administrador para conversar com
//! o serviço: sem eles, o atalho pede a permissão ao Windows (UAC) e abre de novo.
use std::{
    env,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
};

use baiacu_atualizador::pasta::{self, Produto};
use windows_sys::Win32::UI::{
    Shell::ShellExecuteW,
    WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW, SW_SHOWNORMAL},
};

use super::{
    config::caminho_comum,
    windows::{administrador, wide},
};

/// Executável do painel (Flutter), na subpasta `painel` da instalação.
pub(super) const EXE_PAINEL: &str = "Baiacu NFSe - Server Painel.exe";

fn executavel_do_painel() -> io::Result<PathBuf> {
    if let Some(caminho) = env::var_os("BAIACU_PAINEL_EXE").filter(|_| cfg!(debug_assertions)) {
        return Ok(PathBuf::from(caminho));
    }
    Ok(env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::other("Pasta do programa indisponível."))?
        .join("painel")
        .join(EXE_PAINEL))
}

/// Só um Baiacu NFS-e Server fica instalado por computador. Uma cópia de outra pasta não abre o
/// painel (ele mexeria no serviço da instalação): devolve a pasta do servidor instalado.
fn outra_instalacao() -> Option<PathBuf> {
    let instalada = pasta::instalado(Produto::Servidor)?;
    let aqui = caminho_comum(env::current_exe().ok()?.canonicalize().ok()?);
    let mesma = aqui
        .parent()
        .is_some_and(|pasta| pasta::e_a_instalada(pasta, Produto::Servidor));
    (!mesma).then_some(instalada)
}

/// O desinstalador que o instalador deixou na pasta do servidor instalado.
fn desinstalador(pasta: &Path) -> Option<PathBuf> {
    let mut achados: Vec<PathBuf> = std::fs::read_dir(pasta)
        .ok()?
        .filter_map(Result::ok)
        .map(|item| item.path())
        .filter(|caminho| {
            caminho.file_name().and_then(OsStr::to_str).is_some_and(|nome| {
                let nome = nome.to_ascii_lowercase();
                nome.len() == 12 && nome.starts_with("unins") && nome.ends_with(".exe")
            })
        })
        .collect();
    achados.sort();
    achados.into_iter().next()
}

/// Avisa que já há um servidor instalado em outra pasta e oferece abrir a desinstalação dele.
fn pedir_desinstalacao(instalada: &Path) -> io::Result<()> {
    let texto = format!(
        "Já existe um Baiacu NFS-e Server instalado neste computador, em:

{}

Só pode haver um servidor instalado por computador. Para usar este, desinstale antes o servidor instalado. O database e os dados em ProgramData podem ser mantidos na desinstalação.

Abrir a desinstalação do servidor instalado agora?",
        instalada.display()
    );
    let titulo = wide(OsStr::new("Baiacu NFS-e Server"));
    let corpo = wide(OsStr::new(&texto));
    // SAFETY: os textos terminam em NUL e vivem até o retorno da chamada.
    let resposta = unsafe {
        MessageBoxW(null_mut(), corpo.as_ptr(), titulo.as_ptr(), MB_YESNO | MB_ICONWARNING)
    };
    if resposta != IDYES {
        return Ok(());
    }
    let desinstalar = desinstalador(instalada).ok_or_else(|| {
        io::Error::other(
            "O desinstalador do servidor instalado não foi encontrado. Desinstale o Baiacu NFS-e Server em Configurações do Windows > Aplicativos.",
        )
    })?;
    // SAFETY: os textos terminam em NUL e vivem até o retorno da chamada. O desinstalador pede a
    // permissão de administrador ao Windows.
    let r = unsafe {
        ShellExecuteW(
            null_mut(),
            wide(OsStr::new("open")).as_ptr(),
            wide(desinstalar.as_os_str()).as_ptr(),
            null_mut(),
            null_mut(),
            SW_SHOWNORMAL,
        )
    };
    if r as isize <= 32 {
        return Err(io::Error::other(
            "Não foi possível abrir a desinstalação. Desinstale o Baiacu NFS-e Server em Configurações do Windows > Aplicativos.",
        ));
    }
    Ok(())
}

pub(super) fn abrir() -> io::Result<()> {
    if let Some(instalada) = outra_instalacao() {
        return pedir_desinstalacao(&instalada);
    }
    if !administrador() {
        let exe = env::current_exe()?;
        // SAFETY: os textos terminam em NUL e vivem até o retorno da chamada. Se a pessoa
        // recusar a permissão, o Windows devolve erro e não há mais nada a fazer aqui.
        unsafe {
            ShellExecuteW(
                null_mut(),
                wide(OsStr::new("runas")).as_ptr(),
                wide(exe.as_os_str()).as_ptr(),
                wide(OsStr::new("--painel")).as_ptr(),
                null_mut(),
                SW_SHOWNORMAL,
            )
        };
        return Ok(());
    }
    Command::new(executavel_do_painel()?)
        .arg("--baiacu-painel-servidor")
        .spawn()
        .map(|_| ())
        .map_err(|_| {
            io::Error::other("O painel do servidor não foi encontrado. Reinstale o Baiacu NFS-e Server.")
        })
}
