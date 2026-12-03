//! Funções do Windows usadas pela instalação, pelo serviço e pela ponte do painel.
use std::{
    ffi::OsStr,
    io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};

use windows_service::{
    service::{Service, ServiceAccess, ServiceState},
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::ConvertSidToStringSidW, LookupAccountNameW},
    UI::Shell::IsUserAnAdmin,
};

use super::config;

const SEM_JANELA: u32 = 0x0800_0000;

pub(super) fn wide(texto: impl AsRef<OsStr>) -> Vec<u16> {
    texto.as_ref().encode_wide().chain([0]).collect()
}

/// O processo atual tem os direitos de administrador liberados pelo Windows (UAC).
pub(super) fn administrador() -> bool {
    // SAFETY: a função só consulta o token do processo atual.
    unsafe { IsUserAnAdmin() != 0 }
}

fn sistema(nome: &str) -> io::Result<PathBuf> {
    let raiz = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("A pasta do Windows está indisponível."))?;
    Ok(PathBuf::from(raiz).join("System32").join(nome))
}

/// Roda uma ferramenta do Windows sem abrir janela. Devolve se ela terminou com sucesso.
pub(super) fn ferramenta(nome: &str, argumentos: &[&OsStr]) -> io::Result<bool> {
    // A saída da ferramenta não pode cair na saída da ponte: o painel lê ali só JSON.
    Ok(Command::new(sistema(nome)?)
        .args(argumentos)
        .creation_flags(SEM_JANELA)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?
        .success())
}

/// SID da conta virtual do serviço (`NT SERVICE\BaiacuNFSeServer`), em texto.
pub(super) fn sid_servico() -> io::Result<String> {
    let conta = wide(config::CONTA);
    let mut tamanho_sid = 0;
    let mut tamanho_dominio = 0;
    let mut tipo = 0;
    // SAFETY: a primeira chamada só informa os tamanhos necessários.
    unsafe {
        LookupAccountNameW(
            null(),
            conta.as_ptr(),
            null_mut(),
            &mut tamanho_sid,
            null_mut(),
            &mut tamanho_dominio,
            &mut tipo,
        );
    }
    if tamanho_sid == 0 {
        return Err(io::Error::other(
            "A conta do serviço do Baiacu NFS-e Server não foi encontrada. Reinstale o servidor.",
        ));
    }
    // O SID precisa de alinhamento de DWORD.
    let mut sid = vec![0u32; (tamanho_sid as usize).div_ceil(4)];
    let mut dominio = vec![0u16; tamanho_dominio as usize];
    let mut texto = null_mut();
    // SAFETY: os buffers têm os tamanhos informados pela primeira chamada.
    unsafe {
        if LookupAccountNameW(
            null(),
            conta.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut tamanho_sid,
            dominio.as_mut_ptr(),
            &mut tamanho_dominio,
            &mut tipo,
        ) == 0
            || ConvertSidToStringSidW(sid.as_mut_ptr().cast(), &mut texto) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let tamanho = (0..).take_while(|&i| *texto.add(i) != 0).count();
        let convertido = String::from_utf16_lossy(std::slice::from_raw_parts(texto, tamanho));
        LocalFree(texto.cast());
        Ok(convertido)
    }
}

/// Dá à conta do serviço permissão de modificar SÓ a pasta `database` escolhida e o que há
/// dentro dela. Nunca a pasta de cima: um database na Área de Trabalho ou na raiz de um disco
/// levaria a permissão para tudo o que está ao lado dele.
pub(super) fn liberar_database_para_servico(database: &Path) -> io::Result<()> {
    if database
        .file_name()
        .and_then(OsStr::to_str)
        .is_none_or(|nome| !nome.eq_ignore_ascii_case("database"))
    {
        return Err(io::Error::other("Selecione a pasta chamada database."));
    }
    let pasta = database;
    let sid = sid_servico()?;
    let regra = format!("*{sid}:(OI)(CI)M");
    let ok = ferramenta(
        "icacls.exe",
        &[pasta.as_os_str(), OsStr::new("/grant"), OsStr::new(&regra), OsStr::new("/T"), OsStr::new("/C"), OsStr::new("/Q")],
    )?;
    if !ok {
        return Err(io::Error::other(format!(
            "Não foi possível liberar a pasta {} para o serviço do servidor.",
            pasta.display()
        )));
    }
    Ok(())
}

pub(super) enum Servico {
    Ausente,
    Presente(Service),
}

/// Abre o serviço com os direitos pedidos. `Ausente` quando ele não está instalado.
pub(super) fn abrir_servico(acesso: ServiceAccess) -> io::Result<Servico> {
    let gerenciador = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|_| io::Error::other("Não foi possível consultar os serviços do Windows."))?;
    match gerenciador.open_service(config::SERVICO, acesso) {
        Ok(servico) => Ok(Servico::Presente(servico)),
        Err(windows_service::Error::Winapi(erro)) if erro.raw_os_error() == Some(1060) => {
            Ok(Servico::Ausente)
        }
        Err(windows_service::Error::Winapi(erro)) if erro.raw_os_error() == Some(5) => Err(
            io::Error::other("Abra o painel pelo atalho do Baiacu NFS-e Server e permita o acesso de administrador."),
        ),
        Err(erro) => Err(io::Error::other(format!("Não foi possível abrir o serviço do servidor: {erro}"))),
    }
}

pub(super) fn fase(estado: ServiceState) -> &'static str {
    match estado {
        ServiceState::Running => "em_execucao",
        ServiceState::StartPending | ServiceState::ContinuePending => "iniciando",
        ServiceState::StopPending | ServiceState::PausePending => "parando",
        ServiceState::Stopped | ServiceState::Paused => "parado",
    }
}

/// Para o serviço e espera ele terminar.
pub(super) fn parar(servico: &Service) -> io::Result<()> {
    let estado = servico.query_status().map_err(io::Error::other)?.current_state;
    if estado == ServiceState::Stopped {
        return Ok(());
    }
    if estado != ServiceState::StopPending
        && let Err(erro) = servico.stop()
        && servico.query_status().map_err(io::Error::other)?.current_state != ServiceState::Stopped
    {
        return Err(io::Error::other(format!("Não foi possível parar o serviço: {erro}")));
    }
    let limite = Instant::now() + Duration::from_secs(45);
    while servico.query_status().map_err(io::Error::other)?.current_state != ServiceState::Stopped {
        if Instant::now() >= limite {
            return Err(io::Error::other(
                "O serviço do servidor ainda está encerrando. Tente novamente em instantes.",
            ));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Ok(())
}

/// Inicia o serviço e espera ele responder.
pub(super) fn iniciar(servico: &Service) -> io::Result<()> {
    if servico.query_status().map_err(io::Error::other)?.current_state == ServiceState::Stopped {
        servico
            .start::<&str>(&[])
            .map_err(|erro| io::Error::other(format!("Não foi possível iniciar o serviço: {erro}")))?;
    }
    let limite = Instant::now() + Duration::from_secs(20);
    loop {
        match servico.query_status().map_err(io::Error::other)?.current_state {
            ServiceState::Running => return Ok(()),
            ServiceState::Stopped => {
                return Err(io::Error::other(
                    "O serviço do servidor não iniciou. Confira os logs do servidor.",
                ));
            }
            _ if Instant::now() >= limite => {
                return Err(io::Error::other("O serviço do servidor demorou para iniciar."));
            }
            _ => std::thread::sleep(Duration::from_millis(150)),
        }
    }
}
