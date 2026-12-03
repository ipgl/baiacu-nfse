//! O serviço do Windows. Funciona com ou sem o painel aberto: o painel só acompanha e configura.
//! O trabalho é do motor (`motor.rs`); aqui ficam o controle do serviço e o canal
//! administrativo do painel local.
use std::{ffi::OsString, io, sync::Arc, time::Duration};

use tokio::sync::watch;
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

use super::{
    canal, config,
    motor::{self, Fim},
};

define_windows_service!(entrada, principal);

pub(super) fn executar() -> windows_service::Result<()> {
    service_dispatcher::start(config::SERVICO, entrada)
}

fn principal(_: Vec<OsString>) {
    let (parar, encerramento) = watch::channel(false);
    let Ok(handle) = service_control_handler::register(config::SERVICO, move |controle| {
        match controle {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                parar.send_replace(true);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    }) else {
        return;
    };
    let status = |estado, codigo| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: estado,
        controls_accepted: if estado == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(codigo),
        checkpoint: u32::from(estado == ServiceState::StartPending),
        wait_hint: if estado == ServiceState::StartPending {
            Duration::from_secs(20)
        } else {
            Duration::ZERO
        },
        process_id: None,
    };
    let _ = handle.set_service_status(status(ServiceState::StartPending, 0));
    let resultado = super::InstanciaServidor::abrir()
        .map_err(Into::into)
        .and_then(|_instancia| {
            motor::rodar(
                encerramento,
                |motor| {
                    let canal = canal::criar().map_err(|erro| {
                        io::Error::other(format!(
                            "Não foi possível abrir o canal administrativo: {erro}"
                        ))
                    })?;
                    let motor = Arc::clone(motor);
                    std::thread::spawn(move || canal::atender(canal, |linha| motor.despachar(linha)));
                    Ok(())
                },
                || {
                    handle
                        .set_service_status(status(ServiceState::Running, 0))
                        .map_err(io::Error::other)
                },
            )
        });
    match &resultado {
        Err(erro) => nucleo::registro::erro("servidor", &format!("Falha no serviço: {erro}")),
        Ok(Fim::Reiniciar) => {
            nucleo::registro::info("servidor", "servico=reiniciando (configuração alterada)");
        }
        Ok(Fim::Encerrado) => {}
    }
    nucleo::registro::info("servidor", "servico=encerrado");
    nucleo::registro::sincronizar();
    // Um código de erro faz o Windows reiniciar o serviço conforme as ações de recuperação; é
    // também o caminho do reinício pedido pelo painel web (a configuração mudou).
    let _ = handle.set_service_status(status(
        ServiceState::Stopped,
        if matches!(resultado, Ok(Fim::Encerrado)) { 0 } else { 1064 },
    ));
}
