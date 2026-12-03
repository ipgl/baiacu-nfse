//! Canal administrativo local entre o painel e o serviço (pipe nomeado).
//!
//! Só o Windows e os administradores abrem o canal, e o painel confere que do outro lado está
//! o processo do serviço do Baiacu antes de enviar qualquer pedido.
use std::{
    ffi::{OsStr, c_void},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle},
    ptr::null_mut,
};

use serde_json::Value;
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX},
    System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
        PIPE_REJECT_REMOTE_CLIENTS, WaitNamedPipeW,
    },
};

use super::{config::PIPE, windows::wide};

const LIMITE_PEDIDO: u64 = 64 * 1024;
const LIMITE_RESPOSTA: u64 = 16 * 1024 * 1024;

/// Cria o canal do lado do serviço. Falha se outro processo já tiver criado um canal com o
/// mesmo nome.
pub(super) fn criar() -> io::Result<File> {
    let sddl = wide(OsStr::new("D:P(A;;GA;;;SY)(A;;GA;;;BA)"));
    let mut descritor: *mut c_void = null_mut();
    // SAFETY: o texto termina em NUL e a API grava o descritor no ponteiro de saída.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut descritor, null_mut())
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let seguranca = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descritor,
        bInheritHandle: 0,
    };
    // SAFETY: o nome e o descritor vivem até o retorno da API.
    let handle = unsafe {
        CreateNamedPipeW(
            wide(OsStr::new(PIPE)).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            &seguranca,
        )
    };
    // SAFETY: o descritor já foi consumido pela criação do canal.
    unsafe { LocalFree(descritor) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: o handle é válido e passa a pertencer ao `File`.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Atende um pedido por vez, para sempre. Cada conexão leva uma linha e recebe outra.
pub(super) fn atender(mut canal: File, despachar: impl Fn(&str) -> Value) {
    loop {
        let handle = canal.as_raw_handle();
        // SAFETY: `canal` mantém o handle aberto e a conexão é síncrona.
        if unsafe { ConnectNamedPipe(handle, null_mut()) } == 0
            && io::Error::last_os_error().raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32)
        {
            nucleo::registro::aviso("servidor", "canal_administrativo=encerrado");
            return;
        }
        let mut linha = String::new();
        if BufReader::new((&canal).take(LIMITE_PEDIDO))
            .read_line(&mut linha)
            .is_ok_and(|n| n > 0)
        {
            let resposta = despachar(&linha);
            let _ = writeln!(canal, "{resposta}");
            // SAFETY: o handle continua aberto.
            unsafe { FlushFileBuffers(handle) };
        }
        // SAFETY: o handle continua aberto; a próxima volta espera outro cliente.
        unsafe { DisconnectNamedPipe(handle) };
    }
}

/// Envia um pedido ao serviço cujo processo é `pid_servico` e devolve a resposta.
pub(super) fn consultar(pid_servico: u32, pedido: &Value) -> io::Result<Value> {
    let abrir = || OpenOptions::new().read(true).write(true).open(PIPE);
    let mut canal = match abrir() {
        Err(erro) if erro.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
            // SAFETY: o nome termina em NUL e a espera tem prazo.
            if unsafe { WaitNamedPipeW(wide(OsStr::new(PIPE)).as_ptr(), 2000) } == 0 {
                return Err(io::Error::other("O serviço do servidor está ocupado. Tente novamente."));
            }
            abrir()?
        }
        Err(erro) if erro.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::other("O serviço do servidor ainda está iniciando."));
        }
        resultado => resultado?,
    };
    let mut pid = 0;
    // SAFETY: o handle pertence a `canal` e `pid` é uma saída válida.
    if unsafe { GetNamedPipeServerProcessId(canal.as_raw_handle(), &mut pid) } == 0
        || pid != pid_servico
    {
        return Err(io::Error::other(
            "O canal administrativo não pertence ao serviço do Baiacu NFS-e Server.",
        ));
    }
    writeln!(canal, "{pedido}")?;
    let mut resposta = String::new();
    BufReader::new(canal.take(LIMITE_RESPOSTA)).read_line(&mut resposta)?;
    serde_json::from_str(&resposta)
        .map_err(|_| io::Error::other("O serviço do servidor respondeu de forma inesperada."))
}
