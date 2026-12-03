//! Pastas e configuração do Baiacu NFS-e Server.
//!
//! No Windows: programa em `Program Files\Baiacu NFS-e Server\baiacu_servico.exe` (o painel em
//! `painel\`); dados, logs e configuração em `ProgramData\Baiacu NFS-e Server`, protegidos para o
//! Windows, os administradores e a conta do serviço.
//!
//! No Linux (contêiner): dados, logs e configuração na pasta de `BAIACU_DADOS` (padrão `/dados`,
//! o volume do contêiner).
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub(super) const SERVICO: &str = "BaiacuNFSeServer";
#[cfg(windows)]
pub(super) const CONTA: &str = r"NT SERVICE\BaiacuNFSeServer";
/// Como o serviço aparece em Serviços do Windows.
#[cfg(windows)]
pub(super) const NOME_EXIBIDO: &str = "Baiacu NFSe - Server";
#[cfg(windows)]
pub(super) const PIPE: &str = r"\\.\pipe\BaiacuNFSe.Server.Admin.v1";
pub(super) const PORTA_PADRAO: u16 = 8443;
/// Porta do painel web quando ninguém escolheu outra.
pub(super) const PORTA_WEB_PADRAO: u16 = 8444;
#[cfg(windows)]
const PASTA_DADOS: &str = "Baiacu NFS-e Server";

#[cfg(windows)]
fn program_data() -> io::Result<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr::null_mut};
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath},
    };
    let mut caminho = null_mut();
    // SAFETY: o Windows devolve um UTF-16 terminado em NUL e alocado pelo COM.
    unsafe {
        let resultado = SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, null_mut(), &mut caminho);
        if resultado < 0 || caminho.is_null() {
            CoTaskMemFree(caminho.cast());
            return Err(io::Error::other("A pasta ProgramData do Windows está indisponível."));
        }
        let tamanho = (0..).take_while(|&i| *caminho.add(i) != 0).count();
        let pasta = OsString::from_wide(std::slice::from_raw_parts(caminho, tamanho));
        CoTaskMemFree(caminho.cast());
        Ok(PathBuf::from(pasta))
    }
}

/// A pasta de dados do servidor. Windows: `ProgramData\Baiacu NFS-e Server` (em desenvolvimento,
/// `BAIACU_SERVIDOR_DADOS` troca a pasta, para testar a ponte sem mexer na instalação do
/// computador). Linux: `BAIACU_DADOS`, ou `/dados`.
pub(super) fn dados() -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        #[cfg(debug_assertions)]
        if let Some(pasta) = std::env::var_os("BAIACU_SERVIDOR_DADOS").filter(|p| !p.is_empty()) {
            return Ok(PathBuf::from(pasta));
        }
        Ok(program_data()?.join(PASTA_DADOS))
    }
    #[cfg(not(windows))]
    {
        Ok(std::env::var_os("BAIACU_DADOS")
            .filter(|p| !p.is_empty())
            .map_or_else(|| PathBuf::from("/dados"), PathBuf::from))
    }
}

pub(super) fn logs() -> io::Result<PathBuf> {
    Ok(dados()?.join("logs"))
}

/// Logs do painel e da ponte que ele usa, separados dos logs do serviço.
pub(super) fn logs_painel() -> io::Result<PathBuf> {
    Ok(logs()?.join("painel"))
}

fn arquivo() -> io::Result<PathBuf> {
    Ok(dados()?.join("servidor.json"))
}

/// O painel do servidor pelo navegador, servido pelo próprio servidor (HTTPS).
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(super) struct PainelWeb {
    #[serde(default)]
    pub(super) ativo: bool,
    /// IP ou domínio de acesso ao painel. Define onde ele escuta (`web::escuta_do_endereco`):
    /// vazio ou localhost, só este computador; um IPv4 deste computador, só ele; outro IPv4 ou
    /// um domínio, todas as redes. A porta é a porta real em que ele escuta.
    #[serde(default)]
    pub(super) endereco: String,
    #[serde(default = "porta_web_padrao")]
    pub(super) porta: u16,
}

impl Default for PainelWeb {
    fn default() -> Self {
        Self { ativo: false, endereco: String::new(), porta: PORTA_WEB_PADRAO }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(super) struct Config {
    /// Pasta que contém a pasta `database`. Vazia enquanto o servidor não foi configurado.
    #[serde(default)]
    pub(super) raiz: Option<PathBuf>,
    #[serde(default = "porta_padrao")]
    pub(super) porta: u16,
    /// Ausente: no Windows, desligado; no Linux, ligado na porta padrão.
    #[serde(default)]
    pub(super) painel_web: Option<PainelWeb>,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    pub(super) conexao_pausada: bool,
}

fn porta_padrao() -> u16 {
    PORTA_PADRAO
}

fn porta_web_padrao() -> u16 {
    PORTA_WEB_PADRAO
}

impl Default for Config {
    fn default() -> Self {
        Self {
            raiz: None,
            porta: PORTA_PADRAO,
            painel_web: None,
            #[cfg(target_os = "linux")]
            conexao_pausada: false,
        }
    }
}

impl Config {
    pub(super) fn ler() -> io::Result<Self> {
        match fs::read(arquivo()?) {
            Ok(dados) => serde_json::from_slice(&dados)
                .map_err(|_| io::Error::other("A configuração do servidor está ilegível.")),
            Err(erro) if erro.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(erro) => Err(erro),
        }
    }

    /// Grava a configuração inteira antes de trocar o arquivo anterior.
    pub(super) fn gravar(&self) -> io::Result<()> {
        let destino = arquivo()?;
        if let Some(pasta) = destino.parent() {
            fs::create_dir_all(pasta)?;
        }
        let temporario = destino.with_extension("tmp");
        let mut saida = File::create(&temporario)?;
        saida.write_all(&serde_json::to_vec_pretty(self)?)?;
        saida.sync_all()?;
        drop(saida);
        fs::rename(temporario, &destino)?;
        #[cfg(unix)]
        File::open(dados()?)?.sync_all()?;
        Ok(())
    }

    /// O painel web em vigor: o configurado ou, sem configuração, o padrão do sistema.
    pub(super) fn painel_web(&self) -> PainelWeb {
        self.painel_web.clone().unwrap_or_else(|| PainelWeb {
            ativo: cfg!(not(windows)),
            ..PainelWeb::default()
        })
    }

    pub(super) fn definir_painel_web(&mut self, ativo: bool, endereco: &str, porta: u16) -> io::Result<()> {
        if porta == 0 {
            return Err(io::Error::other("Informe uma porta entre 1 e 65535 para o painel web."));
        }
        let endereco = endereco.trim();
        let dominio = endereco.strip_suffix('.').unwrap_or(endereco);
        if !endereco.is_empty() && (dominio.len() > 253 || dominio.split('.').any(|parte| {
            parte.is_empty() || parte.len() > 63 || parte.starts_with('-') || parte.ends_with('-')
                || !parte.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })) {
            return Err(io::Error::other(
                "Informe um IPv4 ou domínio para o painel web (por exemplo, painel.empresa.com.br).",
            ));
        }
        if ativo && porta == self.porta {
            return Err(io::Error::other("O painel web precisa de uma porta diferente da porta dos computadores."));
        }
        self.painel_web = Some(PainelWeb { ativo, endereco: endereco.to_owned(), porta });
        self.gravar()
    }
}

/// A raiz de um database escolhido: a pasta acima de `database`.
pub(super) fn raiz_do_database(pasta: &Path) -> Option<PathBuf> {
    let nome = pasta.file_name()?.to_str()?;
    nome.eq_ignore_ascii_case("database").then(|| pasta.parent().map(Path::to_path_buf))?
}

pub(super) fn existe_database(raiz: &Path) -> bool {
    raiz.join("database").join("dados.db").is_file()
}

/// Tira o prefixo `\\?\` que `canonicalize` põe no Windows: o firewall não aceita esse formato
/// e ele apareceria no caminho do serviço e no painel.
pub(super) fn caminho_comum(caminho: PathBuf) -> PathBuf {
    match caminho.to_str().and_then(|texto| texto.strip_prefix(r"\\?\")) {
        Some(resto) if resto.as_bytes().get(1) == Some(&b':') => PathBuf::from(resto),
        _ => caminho,
    }
}

/// A pasta com o painel para o navegador (o `flutter build web`): `painel-web` ao lado do
/// executável, ou `BAIACU_PAINEL_WEB`.
pub(super) fn pasta_painel_web() -> Option<PathBuf> {
    if let Some(pasta) = std::env::var_os("BAIACU_PAINEL_WEB").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(pasta));
    }
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("painel-web"))
}
