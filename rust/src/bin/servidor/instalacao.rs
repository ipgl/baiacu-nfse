//! Instalação do serviço, chamada pelo instalador (com direitos de administrador).
//!
//! O serviço usa uma conta virtual só dele, sem os poderes do SYSTEM. O Windows o inicia
//! sozinho depois da rede e o reinicia em caso de falha.
use std::{
    error::Error,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use windows_service::{
    service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceSidType,
        ServiceStartType, ServiceType,
    },
    service_manager::{ServiceManager, ServiceManagerAccess},
};

use super::{
    config::{self, Config, caminho_comum},
    windows::{self, Servico, ferramenta},
};

const REGRA_FIREWALL: &str = "Baiacu NFS-e Server";
/// O serviço só pode apontar para um executável que usuários comuns não alteram: o da pasta que o
/// instalador do servidor protegeu e registrou.
fn executavel_instalado() -> Result<PathBuf, Box<dyn Error>> {
    let exe = caminho_comum(std::env::current_exe()?.canonicalize()?);
    let instalada = exe.parent().is_some_and(|pasta| {
        baiacu_atualizador::pasta::e_a_instalada(pasta, baiacu_atualizador::pasta::Produto::Servidor)
    });
    if !instalada {
        return Err(io::Error::other(
            "O serviço só roda na pasta em que o instalador do Baiacu NFS-e Server pôs o programa. Instale o servidor pelo instalador dele.",
        )
        .into());
    }
    Ok(exe)
}

/// Protege `ProgramData\Baiacu NFS-e Server`: Windows e administradores com controle total,
/// a conta do serviço com permissão de modificar e mais ninguém.
fn proteger_dados(dados: &Path, sid: &str) -> Result<(), Box<dyn Error>> {
    for pasta in [dados.to_path_buf(), dados.join("logs"), dados.join("logs").join("painel"), dados.join("database")] {
        fs::create_dir_all(&pasta)?;
    }
    let sistema = "*S-1-5-18:(OI)(CI)F";
    let administradores = "*S-1-5-32-544:(OI)(CI)F";
    let servico = format!("*{sid}:(OI)(CI)M");
    let ok = ferramenta(
        "icacls.exe",
        &[
            dados.as_os_str(),
            OsStr::new("/inheritance:r"),
            OsStr::new("/grant:r"),
            OsStr::new(sistema),
            OsStr::new(administradores),
            OsStr::new(&servico),
            OsStr::new("/Q"),
        ],
    )?;
    if !ok {
        return Err(io::Error::other("Não foi possível proteger a pasta de dados do servidor.").into());
    }
    // O que já existia dentro passa a herdar a proteção da pasta.
    let filhos = dados.join("*");
    ferramenta(
        "icacls.exe",
        &[filhos.as_os_str(), OsStr::new("/reset"), OsStr::new("/T"), OsStr::new("/C"), OsStr::new("/Q")],
    )?;
    Ok(())
}

fn configurar_firewall(exe: &Path) -> io::Result<()> {
    remover_firewall();
    let programa = format!("program={}", exe.display());
    let nome = format!("name={REGRA_FIREWALL}");
    let ok = ferramenta(
        "netsh.exe",
        &[
            OsStr::new("advfirewall"),
            OsStr::new("firewall"),
            OsStr::new("add"),
            OsStr::new("rule"),
            OsStr::new(&nome),
            OsStr::new("dir=in"),
            OsStr::new("action=allow"),
            OsStr::new("protocol=TCP"),
            OsStr::new(&programa),
            OsStr::new("enable=yes"),
            OsStr::new("profile=any"),
        ],
    )?;
    if !ok {
        nucleo::registro::aviso("servidor", "instalacao=firewall_indisponivel");
    }
    Ok(())
}

fn remover_firewall() {
    let nome = format!("name={REGRA_FIREWALL}");
    let _ = ferramenta(
        "netsh.exe",
        &[OsStr::new("advfirewall"), OsStr::new("firewall"), OsStr::new("delete"), OsStr::new("rule"), OsStr::new(&nome)],
    );
}

/// Cria ou atualiza o serviço e o inicia. Pode ser repetido a cada atualização.
pub(super) fn instalar() -> Result<(), Box<dyn Error>> {
    let exe = executavel_instalado()?;
    let gerenciador = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )?;
    let info = ServiceInfo {
        name: config::SERVICO.into(),
        display_name: config::NOME_EXIBIDO.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.clone(),
        launch_arguments: vec!["--servico".into()],
        dependencies: Vec::new(),
        account_name: Some(config::CONTA.into()),
        account_password: None,
    };
    let acesso = ServiceAccess::QUERY_STATUS
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::QUERY_CONFIG;
    let servico = match gerenciador.open_service(config::SERVICO, acesso) {
        Ok(servico) => {
            windows::parar(&servico)?;
            servico.change_config(&info)?;
            servico
        }
        Err(_) => gerenciador.create_service(&info, acesso)?,
    };
    servico.set_description(
        "Recebe as conexões dos computadores com o Baiacu NFS-e no modo cliente.",
    )?;
    servico.set_delayed_auto_start(true)?;
    servico.set_config_service_sid_info(ServiceSidType::Unrestricted)?;
    let reiniciar = |segundos| ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: Duration::from_secs(segundos),
    };
    servico.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 60 * 60)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![reiniciar(5), reiniciar(15), reiniciar(60)]),
    })?;
    // Também reinicia quando o serviço termina com erro, não só quando o processo cai.
    servico.set_failure_actions_on_non_crash_failures(true)?;
    // Sem o privilégio de personificar outras contas, que o servidor não usa.
    let nome = OsStr::new(config::SERVICO);
    ferramenta("sc.exe", &[OsStr::new("privs"), nome, OsStr::new("SeChangeNotifyPrivilege/SeCreateGlobalPrivilege")])?;
    // Administradores controlam o serviço; os demais usuários só consultam a situação.
    ferramenta("sc.exe", &[OsStr::new("sdset"), nome, OsStr::new("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;CCLCSWLORC;;;AU)")])?;

    let sid = windows::sid_servico()?;
    let dados = config::dados()?;
    proteger_dados(&dados, &sid)?;
    if let Some(raiz) = Config::ler()?.raiz
        && !raiz.starts_with(&dados)
        && raiz.is_dir()
    {
        windows::liberar_database_para_servico(&raiz.join("database"))?;
    }
    configurar_firewall(&exe)?;
    windows::iniciar(&servico)?;
    Ok(())
}

/// Para o serviço (o instalador chama antes de trocar os arquivos).
pub(super) fn parar() -> Result<(), Box<dyn Error>> {
    if let Servico::Presente(servico) =
        windows::abrir_servico(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP)?
    {
        windows::parar(&servico)?;
    }
    Ok(())
}

/// Remove o serviço e a regra do firewall. Os dados ficam, a menos que o instalador os apague.
pub(super) fn desinstalar() -> Result<(), Box<dyn Error>> {
    if let Servico::Presente(servico) = windows::abrir_servico(
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    )? {
        windows::parar(&servico)?;
        servico.delete()?;
    }
    remover_firewall();
    Ok(())
}
