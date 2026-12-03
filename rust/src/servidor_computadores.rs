//! Admissão de computadores no transporte HTTPS. A conta do operador é verificada depois.
use std::{
    collections::BTreeMap,
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use openssl::sha::sha256;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

const LIMITE: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Situacao {
    Pendente,
    Liberado,
    Bloqueado,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Computador {
    pub nome: String,
    pub ip: String,
    pub situacao: Situacao,
    /// Versão do Baiacu informada pelo computador na última conexão.
    #[serde(default)]
    pub versao: String,
    /// Versão do Windows informada pelo computador na última conexão.
    #[serde(default)]
    pub sistema: String,
    /// Segundos desde 1970 (UTC) da primeira e da última conexão.
    #[serde(default)]
    pub primeiro_acesso: i64,
    #[serde(default)]
    pub ultimo_acesso: i64,
    /// Nome da última conta que entrou por este computador.
    #[serde(default)]
    pub ultimo_operador: String,
}

/// Dados que o computador informa ao conectar.
#[derive(Default)]
pub struct Identificacao<'a> {
    pub credencial: &'a str,
    pub nome: &'a str,
    pub versao: &'a str,
    pub sistema: &'a str,
}

fn agora() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn texto_limpo(texto: &str, maximo: usize) -> String {
    texto.chars().filter(|c| !c.is_control()).take(maximo).collect()
}

struct Sessao {
    vigencia: watch::Sender<()>,
    conexoes: BTreeMap<u32, Option<u32>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Registro {
    aprovar: bool,
    computadores: BTreeMap<String, Computador>,
}

struct Estado {
    registro: Registro,
    sessoes: BTreeMap<String, Sessao>,
}

pub struct ControleComputadores {
    arquivo: PathBuf,
    estado: Mutex<Estado>,
    pub(crate) sessoes: Arc<crate::servidor_sessoes::Sessoes>,
}

pub enum Admissao {
    Pendente,
    Bloqueado,
    Indisponivel,
}

pub struct ConexaoComputador {
    id: String,
    conexao: u32,
    pub nome: String,
    pub revogacao: watch::Receiver<()>,
    controle: Arc<ControleComputadores>,
}

impl ConexaoComputador {
    /// Guarda quem entrou por este computador, para a lista de dispositivos.
    pub(crate) fn registrar_operador(&self, operador: &str) {
        let Ok(mut estado) = self.controle.estado.lock() else {
            return;
        };
        let operador = texto_limpo(operador, 80);
        let Some(computador) = estado.registro.computadores.get(&self.id) else {
            return;
        };
        if computador.ultimo_operador == operador {
            return;
        }
        let mut registro = estado.registro.clone();
        if let Some(computador) = registro.computadores.get_mut(&self.id) {
            computador.ultimo_operador = operador;
        }
        if self.controle.salvar(&registro).is_ok() {
            estado.registro = registro;
        }
    }

    pub(crate) fn registrar_ping(&self, ms: u32) {
        if let Ok(mut estado) = self.controle.estado.lock()
            && let Some(sessao) = estado.sessoes.get_mut(&self.id)
            && sessao.vigencia.subscribe().same_channel(&self.revogacao)
            && let Some(ping) = sessao.conexoes.get_mut(&self.conexao)
        {
            *ping = Some(ms);
        }
    }
}

impl Drop for ConexaoComputador {
    fn drop(&mut self) {
        if let Ok(mut estado) = self.controle.estado.lock()
            && let Some(sessao) = estado.sessoes.get_mut(&self.id)
            && sessao.vigencia.subscribe().same_channel(&self.revogacao)
        {
            sessao.conexoes.remove(&self.conexao);
        }
    }
}

#[derive(Serialize)]
pub struct ComputadorVisivel {
    id: String,
    #[serde(flatten)]
    dados: Computador,
    conexoes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    ping_ms: Option<u32>,
}

impl ControleComputadores {
    pub fn painel_sessoes(&self) -> serde_json::Value { self.sessoes.painel() }

    pub fn abrir(arquivo: PathBuf, aprovar: bool) -> io::Result<Self> {
        let registro = match fs::read(&arquivo) {
            Ok(dados) => serde_json::from_slice(&dados)
                .or_else(|_| {
                    serde_json::from_slice(&dados).map(|computadores| Registro {
                        aprovar,
                        computadores,
                    })
                })
                .map_err(|_| io::Error::other("Cadastro de computadores inválido."))?,
            Err(erro) if erro.kind() == io::ErrorKind::NotFound => Registro {
                computadores: BTreeMap::new(),
                aprovar,
            },
            Err(erro) => return Err(erro),
        };
        Ok(Self {
            arquivo,
            sessoes: Arc::default(),
            estado: Mutex::new(Estado {
                registro,
                sessoes: BTreeMap::new(),
            }),
        })
    }

    fn salvar(&self, registro: &Registro) -> io::Result<()> {
        use std::io::Write;
        // Grava a cópia completa antes de trocar o arquivo: uma queda no meio não deixa o
        // cadastro pela metade.
        let temporario = self.arquivo.with_extension("tmp");
        let mut arquivo = fs::File::create(&temporario)?;
        arquivo.write_all(&serde_json::to_vec(registro)?)?;
        arquivo.sync_all()?;
        drop(arquivo);
        fs::rename(temporario, &self.arquivo)
    }

    pub fn definir_aprovacao(&self, aprovar: bool) -> io::Result<()> {
        let mut estado = self
            .estado
            .lock()
            .map_err(|_| io::Error::other("Cadastro de computadores indisponível."))?;
        if estado.registro.aprovar != aprovar {
            let mut registro = estado.registro.clone();
            registro.aprovar = aprovar;
            self.salvar(&registro)?;
            estado.registro = registro;
        }
        Ok(())
    }

    pub fn admitir(
        self: &Arc<Self>,
        dados: &Identificacao<'_>,
        ip: std::net::IpAddr,
        conexao: u32,
    ) -> Result<ConexaoComputador, Admissao> {
        let credencial = dados.credencial;
        if credencial.len() != 64 || !credencial.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Admissao::Bloqueado);
        }
        let id = hex::encode(sha256(credencial.as_bytes()));
        let nome = texto_limpo(dados.nome, 80);
        let nome = if nome.trim().is_empty() { "Computador".to_owned() } else { nome };
        let agora = agora();
        let mut estado = self.estado.lock().map_err(|_| Admissao::Indisponivel)?;
        if !estado.registro.computadores.contains_key(&id)
            && estado.registro.computadores.len() >= LIMITE
        {
            return Err(Admissao::Indisponivel);
        }
        // Grava a chegada e os dados informados antes de decidir: um computador pendente ou
        // bloqueado também aparece com o último acesso na lista de dispositivos.
        let mut registro = estado.registro.clone();
        let aprovar = registro.aprovar;
        let computador = registro.computadores.entry(id.clone()).or_insert_with(|| Computador {
            nome: nome.clone(),
            ip: String::new(),
            situacao: if aprovar { Situacao::Pendente } else { Situacao::Liberado },
            versao: String::new(),
            sistema: String::new(),
            primeiro_acesso: agora,
            ultimo_acesso: agora,
            ultimo_operador: String::new(),
        });
        computador.nome = nome.clone();
        computador.ip = ip.to_string();
        computador.ultimo_acesso = agora;
        if computador.primeiro_acesso == 0 {
            computador.primeiro_acesso = agora;
        }
        if !dados.versao.is_empty() {
            computador.versao = texto_limpo(dados.versao, 32);
        }
        if !dados.sistema.is_empty() {
            computador.sistema = texto_limpo(dados.sistema, 120);
        }
        let situacao = computador.situacao;
        self.salvar(&registro).map_err(|_| Admissao::Indisponivel)?;
        estado.registro = registro;
        match situacao {
            Situacao::Pendente => return Err(Admissao::Pendente),
            Situacao::Bloqueado => return Err(Admissao::Bloqueado),
            Situacao::Liberado => {}
        }
        let sessao = estado.sessoes.entry(id.clone()).or_insert_with(|| Sessao {
            vigencia: watch::channel(()).0,
            conexoes: BTreeMap::new(),
        });
        sessao.conexoes.insert(conexao, None);
        Ok(ConexaoComputador {
            id,
            conexao,
            nome,
            revogacao: sessao.vigencia.subscribe(),
            controle: Arc::clone(self),
        })
    }

    pub fn listar(&self) -> io::Result<(bool, Vec<ComputadorVisivel>)> {
        let estado = self
            .estado
            .lock()
            .map_err(|_| io::Error::other("Cadastro de computadores indisponível."))?;
        let computadores = estado
            .registro
            .computadores
            .iter()
            .map(|(id, computador)| {
                let sessao = estado.sessoes.get(id);
                ComputadorVisivel {
                    id: id.clone(),
                    dados: computador.clone(),
                    conexoes: sessao.map_or(0, |sessao| sessao.conexoes.len()),
                    ping_ms: sessao
                        .and_then(|sessao| sessao.conexoes.values().flatten().copied().min()),
                }
            })
            .collect();
        Ok((estado.registro.aprovar, computadores))
    }

    /// Nome cadastrado de um computador, para a lista de operações.
    pub fn nome(&self, id: &str) -> Option<String> {
        let estado = self.estado.lock().ok()?;
        estado.registro.computadores.get(id).map(|c| c.nome.clone())
    }

    pub fn alterar(&self, id: &str, situacao: Option<Situacao>) -> io::Result<()> {
        let mut estado = self
            .estado
            .lock()
            .map_err(|_| io::Error::other("Cadastro de computadores indisponível."))?;
        let mut registro = estado.registro.clone();
        let computador = registro
            .computadores
            .get_mut(id)
            .ok_or_else(|| io::Error::other("Computador não encontrado."))?;
        if let Some(situacao) = situacao {
            computador.situacao = situacao;
        } else {
            registro.computadores.remove(id);
        }
        self.salvar(&registro)?;
        estado.registro = registro;
        if situacao != Some(Situacao::Liberado) {
            // Fechar o canal acorda todas as conexões que ainda usavam esta autorização.
            estado.sessoes.remove(id);
        }
        Ok(())
    }
}
