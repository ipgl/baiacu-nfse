//! Conexão autenticada do aplicativo e do protocolo de cadastros.
#[path = "servidor_aplicativo.rs"]
mod aplicativo;

use std::{
    collections::HashMap,
    error::Error,
    io,
    path::Path,
    pin::Pin,
    sync::atomic::{AtomicU32, Ordering},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use openssl::{
    memcmp,
    sha::sha256,
    ssl::{Ssl, SslAcceptor, SslFiletype, SslMethod},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, Semaphore, broadcast, watch},
    time::timeout,
};
use tokio_openssl::SslStream;
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::StatusCode,
        protocol::WebSocketConfig,
    },
};

use crate::erro::{Erro, Res};
use crate::servidor_computadores::{Admissao, ControleComputadores, Identificacao};
use crate::servidor_operacoes as operacoes;
use crate::servidor_postgres::BancoPostgres;
use crate::servidor_sessoes::{Recurso, Sessoes};
use crate::{banco, cadastro, contexto_cliente, despacho, permissoes, registro};

type Falha = Box<dyn Error + Send + Sync>;
type Socket = WebSocketStream<SslStream<TcpStream>>;
const HANDSHAKE: Duration = Duration::from_secs(8);
const ENVIO: Duration = Duration::from_secs(5);
const LIMITE_MENSAGEM: usize = 5 * 1024 * 1024;
const LIMITE_CONEXOES: usize = 256;
const LIMITE_RETOMADAS: usize = 2048;
const VALIDADE_RETOMADA: Duration = Duration::from_secs(8 * 60 * 60);
const JANELA_EVENTOS: Duration = Duration::from_millis(45);
const LIMITE_LINHAS_EVENTO: usize = 64;
static PROXIMA_CONEXAO: AtomicU32 = AtomicU32::new(1);

struct Estado {
    _base: Option<std::fs::File>,
    sessoes: Arc<Sessoes>,
    identidade_base: String,
    consultas: Arc<Semaphore>,
    aplicativo: Arc<Semaphore>,
    gravacoes: Arc<Semaphore>,
    logins: Arc<Semaphore>,
    autorizacoes_eventos: Arc<Semaphore>,
    eventos: broadcast::Sender<Arc<Evento>>,
    pendentes: Mutex<HashMap<String, LoteEvento>>,
    avisar_eventos: Notify,
    chave_validada: Arc<OnceLock<ChaveValidada>>,
    retomadas: Mutex<HashMap<[u8; 32], Retomada>>,
    postgres: Option<BancoPostgres>,
    computadores: Option<Arc<ControleComputadores>>,
    chaves_mutacao: [Mutex<()>; 64],
    /// Muda quando as tabelas tributárias (versões ou escolha) mudam: cada computador conectado
    /// recebe "tabelas_alteradas" e busca as novas.
    tabelas: Arc<watch::Sender<u64>>,
}

struct Retomada {
    sessao: u32,
    cliente: String,
    usuario: crate::usuarios::Usuario,
    criada: Instant,
}

impl Estado {
    fn emitir_retomada(&self, conexao: u32, cliente: &str, dispositivo: &str, usuario: &crate::usuarios::Usuario) -> Res<Value> {
        let mut retomadas = self
            .retomadas
            .lock()
            .map_err(|_| Erro::runtime("Sessões remotas indisponíveis."))?;
        retomadas.retain(|_, s| s.criada.elapsed() < VALIDADE_RETOMADA);
        if retomadas.len() >= LIMITE_RETOMADAS {
            return Err(Erro::runtime(
                "O servidor atingiu o limite de sessões remotas.",
            ));
        }
        let token = hex::encode(crate::chaves::aleatorio(32));
        self.sessoes.conectar(conexao, conexao, dispositivo, usuario)?;
        retomadas.insert(
            sha256(token.as_bytes()),
            Retomada {
                sessao: conexao,
                cliente: cliente.into(),
                usuario: usuario.clone(),
                criada: Instant::now(),
            },
        );
        Ok(json!({"usuario": usuario, "retomada": token, "sessao": conexao}))
    }

    fn retomar(&self, conexao: u32, cliente: &str, dispositivo: &str, token: &str) -> Res<Value> {
        let invalida = || Erro::novo("SessaoExpirada", "Entre novamente no servidor.");
        if token.len() != 64 {
            return Err(invalida());
        }
        let (sessao, anterior) = {
            let retomadas = self
                .retomadas
                .lock()
                .map_err(|_| Erro::runtime("Sessões remotas indisponíveis."))?;
            retomadas
                .get(&sha256(token.as_bytes()))
                .filter(|s| s.cliente == cliente && s.criada.elapsed() < VALIDADE_RETOMADA)
                .map(|s| (s.sessao, s.usuario.clone()))
                .ok_or_else(invalida)?
        };
        let atual = if let Some(pg) = &self.postgres {
            pg.operador(&anterior).ok()
        } else {
            let chave = self.chave_validada.get().ok_or_else(invalida)?;
            banco::preparar_sessao_servidor(&chave.chave, &chave.sal);
            crate::usuarios::por_id(anterior.id)
                .ok()
                .filter(|u| u.ativo && u.login == anterior.login)
        };
        let Some(usuario) = atual else {
            banco::trancar();
            return Err(invalida());
        };
        permissoes::definir_sessao(Some(&usuario))?;
        // Confere de novo após a consulta, pois a sessão pode ter saído nesse intervalo.
        let retomadas = self.retomadas.lock().map_err(|_| invalida())?;
        if !retomadas.contains_key(&sha256(token.as_bytes())) { return Err(invalida()); }
        self.sessoes.conectar(sessao, conexao, dispositivo, &usuario)?;
        Ok(json!({"usuario": usuario, "retomada": token, "sessao": sessao}))
    }

    fn revogar(&self, sessao: u32) {
        if let Ok(mut sessoes) = self.retomadas.lock() {
            sessoes.retain(|_, r| r.sessao != sessao);
            self.sessoes.encerrar(sessao);
        }
    }
}

struct ChaveValidada {
    chave: Vec<u8>,
    sal: Vec<u8>,
}

struct Evento {
    prestador: String,
    lote: LoteEvento,
}

struct LoteEvento {
    linhas: Option<Vec<Value>>,
    primeira: Instant,
}

fn publicar_alteracao(estado: &Estado, prestador: String, linha: Option<Value>) {
    let mut pendentes = estado
        .pendentes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lote = pendentes.entry(prestador).or_insert_with(|| LoteEvento {
        linhas: Some(Vec::new()),
        primeira: Instant::now(),
    });
    if linha.is_none() {
        lote.linhas = None;
    } else if let (Some(linhas), Some(linha)) = (lote.linhas.as_mut(), linha) {
        if let Some(indice) = linhas
            .iter()
            .position(|v| v["documento"] == linha["documento"])
        {
            linhas[indice] = linha;
        } else if linhas.len() < LIMITE_LINHAS_EVENTO {
            linhas.push(linha);
        } else {
            lote.linhas = None;
        }
    }
    estado.avisar_eventos.notify_one();
}

async fn distribuir_alteracoes(estado: Arc<Estado>) {
    loop {
        estado.avisar_eventos.notified().await;
        tokio::time::sleep(JANELA_EVENTOS).await;
        let pendentes = std::mem::take(
            &mut *estado
                .pendentes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (prestador, lote) in pendentes {
            let _ = estado.eventos.send(Arc::new(Evento { prestador, lote }));
        }
    }
}

struct Distribuidor(tokio::task::JoinHandle<()>);
impl Drop for Distribuidor {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Contexto do próprio servidor (sincronização automática do Cofre). As conexões são numeradas
/// a partir de 1 e nunca chegam a este número.
const CONTEXTO_DO_SERVIDOR: u32 = u32::MAX;

/// Tarefa do Cofre: para junto com o servidor, inclusive uma rodada em andamento.
struct TarefaCofre {
    tarefa: tokio::task::JoinHandle<()>,
    parar: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for TarefaCofre {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
        self.tarefa.abort();
    }
}

/// Sincronização automática do Cofre e manutenção do banco de notas, feitas pelo servidor: os
/// computadores clientes não consultam o ADN por conta própria, cada um pelo mesmo prestador.
/// Começa depois do primeiro acesso de um usuário, quando a chave do banco foi validada.
async fn cuidar_do_cofre(estado: Arc<Estado>, parar: Arc<std::sync::atomic::AtomicBool>) {
    let mut proxima = Instant::now();
    let mut falhas = 0u32;
    let mut cuidou = false;
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let Some(chave) = estado.chave_validada.get() else {
            continue;
        };
        if Instant::now() < proxima {
            continue;
        }
        let (chave, sal) = (chave.chave.clone(), chave.sal.clone());
        let parar_rodada = Arc::clone(&parar);
        let primeira = !cuidou;
        let rodada = tokio::task::spawn_blocking(move || {
            contexto_cliente::com_cliente(CONTEXTO_DO_SERVIDOR, || {
                banco::preparar_sessao_servidor(&chave, &sal);
                despacho::com_acesso_interno("cofre.sincronizar_automaticamente", || {
                    let cancelar = || parar_rodada.load(Ordering::Relaxed);
                    let acompanhar = crate::cofre::Acompanhar {
                        progresso: None,
                        cancelar: Some(&cancelar),
                        dormir: &crate::cofre::dormir_de_verdade,
                    };
                    // A configuração é a das regras do painel; os pares da rodada ficam
                    // reservados para um computador não pedir o mesmo ao mesmo tempo.
                    let mut reserva = None;
                    let resultado = crate::cofre::sincronizar_automatica_com(
                        crate::servidor_regras::atuais().config_do_cofre(),
                        &acompanhar,
                        |pares| reserva = aplicativo::reservar_sincronizacao(pares, false),
                    )?;
                    drop(reserva);
                    let rodou = resultado["rodou"] == true;
                    let sem_rede = resultado["sem_rede"] == true;
                    // Confere o banco de notas uma vez ao começar e depois de cada rodada.
                    if primeira || (rodou && !sem_rede) {
                        match crate::cofre::manutencao() {
                            Ok(m) if m["aviso"].as_str().is_some_and(|a| !a.is_empty()) => {
                                registro::aviso("cofre", &format!("Manutenção do banco de notas: {}", m["aviso"].as_str().unwrap_or_default()));
                            }
                            Ok(_) => {}
                            Err(e) => registro::erro("cofre", &format!("Falha na manutenção do banco de notas: {e}")),
                        }
                    }
                    Ok(resultado)
                })
            })
        })
        .await;
        cuidou = true;
        match rodada {
            Ok(Ok(resultado)) if resultado["rodou"] == true => {
                if resultado["sem_rede"] == true {
                    // Sem internet ou ADN fora: tenta de novo em 5, 10, 20 e 40 minutos.
                    falhas = (falhas + 1).min(4);
                    proxima = Instant::now() + Duration::from_secs(5 * 60 * (1 << (falhas - 1)));
                    operacoes::registrar("Servidor", "", "", "tentou sincronizar o Cofre automaticamente, sem conexão com o ADN", true);
                } else if resultado["cancelado"] != true {
                    falhas = 0;
                    operacoes::registrar("Servidor", "", "", "sincronizou o Cofre automaticamente", false);
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                registro::erro("cofre", &format!("Falha na sincronização automática do Cofre: {e}"));
                proxima = Instant::now() + Duration::from_secs(5 * 60);
            }
            Err(_) => proxima = Instant::now() + Duration::from_secs(5 * 60),
        }
    }
}

struct Conexao(u32);

#[derive(Clone)]
struct Origem {
    cliente: String,
    dispositivo: String,
    /// Nome do computador para a lista de operações do painel.
    computador: String,
}

/// Registra uma ação na lista de operações do painel, com a conta da sessão desta conexão.
/// Roda dentro da sessão do cliente: é ela que permite ler o nome do prestador no cadastro.
fn anotar(conexao: u32, computador: &str, prestador: &str, rotulo: operacoes::Rotulo, falhou: bool) {
    contexto_cliente::com_cliente(conexao, || {
        let operador = permissoes::operador_da_sessao().map(|u| u.nome).unwrap_or_default();
        operacoes::registrar(&operador, computador, prestador, &rotulo.frase(falhou), falhou);
    });
}

struct Presenca<'a> {
    sessoes: &'a Sessoes,
    sessao: Option<u32>,
    conexao: u32,
}

impl Drop for Presenca<'_> {
    fn drop(&mut self) {
        if let Some(sessao) = self.sessao { self.sessoes.desconectar(sessao, self.conexao); }
    }
}

impl Drop for Conexao {
    fn drop(&mut self) {
        permissoes::esquecer_cliente(self.0);
        banco::esquecer_cliente(self.0);
    }
}

#[derive(Deserialize)]
struct Entrada {
    id: u32,
    metodo: Metodo,
    #[serde(default)]
    args: Value,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Metodo {
    Identidade,
    Aplicativo,
    Entrar,
    Retomar,
    Sair,
    Prestadores,
    Listar,
    Obter,
    IniciarEdicao,
    LiberarEdicao,
    Salvar,
    Excluir,
    RegistrarEmissao,
    ConsultarEmissao,
    Acompanhar,
    Parar,
    #[serde(other)]
    Desconhecido,
}

impl Metodo {
    fn nome(self) -> &'static str {
        match self {
            Self::Identidade => "identidade",
            Self::Aplicativo => "aplicativo",
            Self::Entrar => "entrar",
            Self::Retomar => "retomar",
            Self::Sair => "sair",
            Self::Prestadores => "prestadores",
            Self::Listar => "listar",
            Self::Obter => "obter",
            Self::IniciarEdicao => "iniciar_edicao",
            Self::LiberarEdicao => "liberar_edicao",
            Self::Salvar => "salvar",
            Self::Excluir => "excluir",
            Self::RegistrarEmissao => "registrar_emissao",
            Self::ConsultarEmissao => "consultar_emissao",
            Self::Acompanhar => "acompanhar",
            Self::Parar => "parar",
            Self::Desconhecido => "desconhecido",
        }
    }
}

pub fn tls(certificado: &Path, chave: &Path) -> Result<SslAcceptor, openssl::error::ErrorStack> {
    let mut tls = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server())?;
    tls.set_certificate_chain_file(certificado)?;
    tls.set_private_key_file(chave, SslFiletype::PEM)?;
    tls.check_private_key()?;
    Ok(tls.build())
}

pub async fn servir(
    listener: TcpListener,
    tls: SslAcceptor,
    codigo: &str,
) -> Result<(), Box<dyn Error>> {
    servir_com_banco(listener, tls, codigo, None, None).await
}

pub async fn servir_postgres(
    listener: TcpListener,
    tls: SslAcceptor,
    codigo: &str,
    postgres: BancoPostgres,
) -> Result<(), Box<dyn Error>> {
    servir_com_banco(listener, tls, codigo, Some(postgres), None).await
}

pub async fn servir_gerenciado(
    listener: TcpListener, tls: SslAcceptor, codigo: &str,
    postgres: Option<BancoPostgres>, computadores: Arc<ControleComputadores>,
) -> Result<(), Box<dyn Error>> {
    servir_com_banco(listener, tls, codigo, postgres, Some(computadores)).await
}

pub async fn servir_com_codigo_gerenciado(
    listener: TcpListener,
    tls: SslAcceptor,
    codigo: watch::Receiver<[u8; 32]>,
    postgres: Option<BancoPostgres>,
    computadores: Arc<ControleComputadores>,
) -> Result<(), Box<dyn Error>> {
    servir_com_acesso(listener, tls, codigo, postgres, Some(computadores)).await
}

async fn servir_com_banco(
    listener: TcpListener,
    tls: SslAcceptor,
    codigo: &str,
    postgres: Option<BancoPostgres>,
    computadores: Option<Arc<ControleComputadores>>,
) -> Result<(), Box<dyn Error>> {
    if codigo.len() < 24 || !codigo.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(io::Error::other(
            "Configure um código de conexão ASCII com pelo menos 24 caracteres.",
        )
        .into());
    }
    let (_fixo, codigo) = watch::channel(sha256(codigo.as_bytes()));
    servir_com_acesso(listener, tls, codigo, postgres, computadores).await
}

async fn servir_com_acesso(
    listener: TcpListener,
    tls: SslAcceptor,
    codigo: watch::Receiver<[u8; 32]>,
    postgres: Option<BancoPostgres>,
    computadores: Option<Arc<ControleComputadores>>,
) -> Result<(), Box<dyn Error>> {
    let base = if postgres.is_none() { Some(banco::reservar_acesso(true)?) } else { None };
    let (identidade_base, gravacoes) = if let Some(pg) = &postgres {
        (
            pg.identidade().to_owned(),
            crate::servidor_postgres::CONEXOES as usize,
        )
    } else {
        let sal = banco::sal_do_arquivo(None);
        if sal.len() != 16 {
            return Err(io::Error::other("A base do servidor está indisponível.").into());
        }
        (hex::encode(sha256(&sal)), 1)
    };
    let estado = Arc::new(Estado {
        _base: base,
        sessoes: computadores.as_ref().map(|c| Arc::clone(&c.sessoes)).unwrap_or_default(),
        identidade_base,
        consultas: Arc::new(Semaphore::new(12)),
        aplicativo: Arc::new(Semaphore::new(32)),
        gravacoes: Arc::new(Semaphore::new(gravacoes)),
        logins: Arc::new(Semaphore::new(2)),
        autorizacoes_eventos: Arc::new(Semaphore::new(4)),
        eventos: broadcast::channel(64).0,
        pendentes: Mutex::new(HashMap::new()),
        avisar_eventos: Notify::new(),
        chave_validada: Arc::new(OnceLock::new()),
        retomadas: Mutex::new(HashMap::new()),
        postgres,
        computadores,
        chaves_mutacao: std::array::from_fn(|_| Mutex::new(())),
        tabelas: Arc::new(watch::channel(0).0),
    });
    let aviso_tabelas = Arc::clone(&estado.tabelas);
    crate::catalogo::ao_mudar(move || aviso_tabelas.send_modify(|n| *n += 1));
    let _distribuidor = Distribuidor(tokio::spawn(distribuir_alteracoes(Arc::clone(&estado))));
    let _cofre = estado.postgres.is_none().then(|| {
        let parar = Arc::new(std::sync::atomic::AtomicBool::new(false));
        TarefaCofre {
            tarefa: tokio::spawn(cuidar_do_cofre(Arc::clone(&estado), Arc::clone(&parar))),
            parar,
        }
    });
    let tls = Arc::new(tls);
    let conexoes = Arc::new(Semaphore::new(LIMITE_CONEXOES));
    let mut tarefas = tokio::task::JoinSet::new();
    loop {
        let (tcp, _) = tokio::select! {
            resultado = listener.accept() => resultado?,
            _ = tarefas.join_next(), if !tarefas.is_empty() => continue,
        };
        let Ok(vaga) = Arc::clone(&conexoes).try_acquire_owned() else {
            debug(format_args!("fase=aceitar resultado=limite_conexoes"));
            continue;
        };
        let Ok(id) =
            PROXIMA_CONEXAO.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        else {
            return Err(io::Error::other("Limite de identificadores de conexão alcançado.").into());
        };
        let estado = Arc::clone(&estado);
        let tls = Arc::clone(&tls);
        let codigo = codigo.clone();
        tarefas.spawn(async move {
            let _vaga = vaga;
            let inicio = Instant::now();
            let resultado = conectar(tcp, &tls, estado, Arc::new(Conexao(id)), codigo).await;
            debug(format_args!(
                "conexao={id} fase=encerrada duracao_ms={} resultado={}",
                inicio.elapsed().as_millis(),
                if resultado.is_ok() {
                    "normal"
                } else {
                    "interrompida"
                },
            ));
        });
    }
}

/// Diagnóstico do servidor (tempo de cada pedido, conexões, banco). Grava no nível debug do log;
/// a variável BAIACU_SERVER_DEBUG força: =1 grava e =0 não grava, qualquer que seja o nível.
pub(crate) fn debug(msg: std::fmt::Arguments<'_>) {
    static FORCADO: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let forcado = *FORCADO.get_or_init(|| match std::env::var("BAIACU_SERVER_DEBUG").as_deref() {
        Ok("0") => Some(false),
        Ok("1") => Some(true),
        _ => None,
    });
    // O nível é conferido antes de montar o texto: no normal, nada é alocado.
    if forcado.unwrap_or_else(registro::debug_ativo) {
        registro::debug_sem_bloquear("servidor", &msg.to_string());
    }
}

async fn conectar(
    tcp: TcpStream,
    tls: &SslAcceptor,
    estado: Arc<Estado>,
    conexao: Arc<Conexao>,
    mut codigo: watch::Receiver<[u8; 32]>,
) -> Result<(), Falha> {
    tcp.set_nodelay(true)?;
    let ip = tcp.peer_addr()?.ip();
    let inicio = Instant::now();
    let mut origem = Origem { cliente: String::new(), dispositivo: String::new(), computador: String::new() };
    let mut computador = None;
    let mut socket: Socket = timeout(HANDSHAKE, async {
        let mut canal = SslStream::new(Ssl::new(tls.context())?, tcp)?;
        if let Err(erro) = Pin::new(&mut canal).accept().await {
            debug(format_args!("conexao={} fase=tls resultado=recusado", conexao.0));
            return Err(Falha::from(erro));
        }
        let config = WebSocketConfig::default()
            .read_buffer_size(4096)
            .write_buffer_size(4096)
            .max_write_buffer_size(48 * 1024 * 1024)
            .max_message_size(Some(LIMITE_MENSAGEM))
            .max_frame_size(Some(LIMITE_MENSAGEM));
        let socket = accept_hdr_async_with_config(
            canal,
            |pedido: &Request, resposta: Response| {
                if pedido.uri().path() != "/v1/baiacu" || pedido.uri().query().is_some() {
                    return Err(rejeitar(StatusCode::NOT_FOUND));
                }
                let valido = pedido
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "))
                    .is_some_and(|v| memcmp::eq(&sha256(v), &*codigo.borrow_and_update()));
                let identificador = pedido
                    .headers()
                    .get("x-baiacu-cliente")
                    .and_then(|v| v.to_str().ok());
                if valido
                    && let Some(id) = identificador
                        .filter(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    let identificador_dispositivo = pedido.headers().get("x-baiacu-dispositivo")
                        .and_then(|h| h.to_str().ok()).filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
                    let cabecalho = |nome: &str| pedido.headers().get(nome)
                        .and_then(|v| v.to_str().ok()).unwrap_or_default();
                    origem.computador = cabecalho("x-baiacu-nome-pc").chars()
                        .filter(|c| !c.is_control()).take(80).collect();
                    if let Some(controle) = &estado.computadores {
                        let dados = Identificacao {
                            credencial: cabecalho("x-baiacu-dispositivo"),
                            nome: cabecalho("x-baiacu-nome-pc"),
                            versao: cabecalho("x-baiacu-versao"),
                            sistema: cabecalho("x-baiacu-sistema"),
                        };
                        computador = Some(controle.admitir(&dados, ip, conexao.0).map_err(|situacao| {
                            if matches!(situacao, Admissao::Pendente) {
                                registrar_pedido_de_acesso(&dados.credencial, &origem.computador);
                            }
                            rejeitar(match situacao {
                                Admissao::Pendente => StatusCode::PRECONDITION_REQUIRED,
                                Admissao::Bloqueado => StatusCode::FORBIDDEN,
                                Admissao::Indisponivel => StatusCode::SERVICE_UNAVAILABLE,
                            })
                        })?);
                    }
                    origem.cliente.push_str(id);
                    origem.dispositivo = hex::encode(&sha256(identificador_dispositivo.unwrap_or(id).as_bytes())[..16]);
                    return Ok(resposta);
                }
                debug(format_args!("conexao={} fase=autorizacao resultado=recusado", conexao.0));
                Err(rejeitar(StatusCode::UNAUTHORIZED))
            },
            Some(config),
        )
        .await?;
        Ok::<_, Falha>(socket)
    })
    .await??;
    debug(format_args!(
        "cliente={} conexao={} fase=handshake duracao_us={}", origem.cliente, conexao.0,
        inicio.elapsed().as_micros()
    ));
    let mut escopo = None;
    let mut eventos = estado.eventos.subscribe();
    let mut tabelas = estado.tabelas.subscribe();
    let mut tabelas_vivas = true;
    let mut pendente: Option<tokio::task::JoinHandle<(Arc<Evento>, Res<()>)>> = None;
    let mut presenca = Presenca { sessoes: &estado.sessoes, sessao: None, conexao: conexao.0 };
    let mut batida = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(1),
        Duration::from_secs(30),
    );
    batida.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut numero_batida = 0u32;
    let mut operador_sessao = String::new();
    let mut aguardando_pong = None;
    let mut chamadas = tokio::task::JoinSet::new();
    let (avisar, mut avisos) = tokio::sync::mpsc::channel::<Value>(64);
    let limite_login = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(limite_login);
    loop {
        tokio::select! {
            biased;
            _ = codigo.changed() => return Ok(()),
            _ = async {
                if let Some(computador) = &mut computador {
                    let _ = computador.revogacao.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return Ok(()),
            _ = &mut limite_login, if presenca.sessao.is_none() => return Ok(()),
            _ = batida.tick() => {
                if aguardando_pong.is_some() { return Ok(()); }
                numero_batida = numero_batida.wrapping_add(1);
                let inicio = Instant::now();
                let dados = numero_batida.to_be_bytes();
                timeout(ENVIO, socket.send(Message::Ping(dados.to_vec().into()))).await??;
                aguardando_pong = Some(inicio);
            }
            quadro = avisos.recv() => {
                if let Some(quadro) = quadro {
                    enviar(&mut socket, &quadro).await?;
                }
            }
            mudou = tabelas.changed(), if tabelas_vivas && presenca.sessao.is_some() => {
                if mudou.is_err() {
                    tabelas_vivas = false;
                    continue;
                }
                let revisao = *tabelas.borrow_and_update();
                enviar(&mut socket, &json!({"evento":"tabelas_alteradas", "revisao": revisao})).await?;
            }
            chamada = chamadas.join_next(), if !chamadas.is_empty() => {
                if let Some(Ok(quadro)) = chamada {
                    enviar(&mut socket, &quadro).await?;
                }
            }
            mensagem = socket.next() => {
                let Some(mensagem) = mensagem else { return Ok(()) };
                match mensagem? {
                    Message::Text(texto) => {
                        let entrada: Entrada = serde_json::from_str(texto.as_str())?;
                        let id = entrada.id;
                        let metodo = entrada.metodo;
                        if matches!(metodo, Metodo::Aplicativo) {
                            let Some(sessao) = presenca.sessao else {
                                let resposta = despacho::envelope(Err(Erro::trancado("Entre no servidor para continuar.")));
                                enviar(&mut socket, &json!({"id": id, "resposta": resposta})).await?;
                                continue;
                            };
                            if estado.postgres.is_some() || chamadas.len() >= 16 {
                                let erro = if estado.postgres.is_some() {
                                    Erro::novo("OperacaoIndisponivel", "Esta base PostgreSQL ainda não oferece o aplicativo completo.")
                                } else {
                                    Erro::novo("ServidorOcupado", "Aguarde as operações em andamento.")
                                };
                                enviar(&mut socket, &json!({"id": id, "resposta": despacho::envelope(Err(erro))})).await?;
                                continue;
                            }
                            let metodo = entrada.args["metodo"].as_str().unwrap_or_default();
                            let limite = if metodo == "permissoes.preparar_autorizacao" {
                                &estado.logins
                            } else {
                                &estado.aplicativo
                            };
                            let Ok(vaga) = Arc::clone(limite).try_acquire_owned() else {
                                let erro = Erro::novo("ServidorOcupado", "Aguarde as operações em andamento.");
                                enviar(&mut socket, &json!({"id": id, "resposta": despacho::envelope(Err(erro))})).await?;
                                continue;
                            };
                            let banco = Arc::clone(&estado);
                            let c = Arc::clone(&conexao);
                            let avisar = avisar.clone();
                            let nome_pc = origem.computador.clone();
                            chamadas.spawn_blocking(move || {
                                let _vaga = vaga;
                                let enviar_aviso = |aviso: &Value| {
                                    let _ = avisar.try_send(json!({"id": id, "conexao": c.0, "resposta": {"aviso": aviso}}));
                                };
                                let resposta = contexto_cliente::com_cliente(c.0, || {
                                    let _atividade = banco.sessoes.atividade(sessao, c.0, "aplicativo")?;
                                    aplicativo::executar(sessao, &entrada.args, &enviar_aviso)
                                }).unwrap_or_else(|erro| despacho::envelope(Err(erro)));
                                let metodo_app = entrada.args["metodo"].as_str().unwrap_or_default();
                                if let Some(acao) = operacoes::rotulo(metodo_app) {
                                    let prestador = entrada.args["parametros"]["prestador"].as_str()
                                        .map(crate::texto::only_doc).unwrap_or_default();
                                    if resposta.get("ok").is_some()
                                        && matches!(metodo_app, "cadastro.save_prestador_form" | "cadastro.delete_prestador")
                                    {
                                        operacoes::esquecer_nome(&prestador);
                                    }
                                    anotar(c.0, &nome_pc, &prestador, acao, resposta.get("ok").is_none());
                                }
                                if resposta.get("ok").is_some()
                                    && matches!(entrada.args["metodo"].as_str(),
                                        Some("cadastro.save_tomador_form" | "cadastro.delete_tomador"
                                            | "cadastro.set_tomador_grupo" | "cadastro.add_grupo"
                                            | "cadastro.remove_grupo" | "cadastro.rename_grupo"
                                            | "clientes.importar_planilha"))
                                    && let Some(p) = entrada.args["parametros"]["prestador"].as_str()
                                {
                                    let p = crate::texto::only_doc(p);
                                    publicar_alteracao(&banco, p, None);
                                }
                                json!({"id": id, "conexao": c.0, "resposta": resposta})
                            });
                            continue;
                        }
                        let prestador = despacho::texto_ou(&entrada.args, "prestador", "");
                        let prestador = crate::texto::only_doc(prestador);
                        let resposta = executar_pedido(
                            Arc::clone(&estado), Arc::clone(&conexao), entrada, presenca.sessao, &origem,
                        ).await;
                        if resposta.get("ok").is_some() {
                            match metodo {
                                Metodo::Entrar | Metodo::Retomar => {
                                    presenca.sessao = resposta["ok"]["sessao"].as_u64().map(|n| n as u32);
                                    // Quem acaba de entrar busca as tabelas; só avisa as próximas mudanças.
                                    tabelas.borrow_and_update();
                                    let nome = resposta["ok"]["usuario"]["nome"].as_str().unwrap_or_default();
                                    if matches!(metodo, Metodo::Entrar) {
                                        operacoes::registrar(nome, &origem.computador, "", "entrou no Baiacu", false);
                                        if let Some(pc) = &computador {
                                            pc.registrar_operador(nome);
                                        }
                                    }
                                    operador_sessao = nome.to_owned();
                                }
                                Metodo::Sair => {
                                    operacoes::registrar(&operador_sessao, &origem.computador, "", "saiu do Baiacu", false);
                                }
                                Metodo::Acompanhar => {
                                    if let Some(tarefa) = pendente.take() { tarefa.abort(); }
                                    eventos = estado.eventos.subscribe();
                                    escopo = Some(prestador);
                                }
                                Metodo::Parar => {
                                    if let Some(tarefa) = pendente.take() { tarefa.abort(); }
                                    escopo = None;
                                }
                                _ => {}
                            }
                        }
                        let inicio = Instant::now();
                        enviar(&mut socket, &json!({"id": id, "conexao": conexao.0, "resposta": resposta})).await?;
                        debug(format_args!("conexao={} pedido={id} fase=resposta duracao_us={}", conexao.0, inicio.elapsed().as_micros()));
                        if matches!(metodo, Metodo::Sair) { return Ok(()); }
                    }
                    Message::Pong(dados) => {
                        if dados.as_ref() == numero_batida.to_be_bytes()
                            && let Some(inicio) = aguardando_pong.take()
                        {
                            if let Some(controle) = &computador
                                && let Ok(ms) = inicio.elapsed().as_millis().try_into()
                            {
                                controle.registrar_ping(ms);
                            }
                            if let Some(sessao) = presenca.sessao {
                                estado.sessoes.contato(sessao, conexao.0)?;
                            }
                        }
                    }
                    Message::Ping(_) => timeout(ENVIO, socket.flush()).await??,
                    Message::Close(_) => return Ok(()),
                    _ => return Ok(()),
                }
            }
            evento = eventos.recv(), if escopo.is_some() && pendente.is_none() => {
                match evento {
                    Ok(evento) if escopo.as_ref() == Some(&evento.prestador) => {
                        let c = Arc::clone(&conexao);
                        let banco = Arc::clone(&estado);
                        pendente = Some(tokio::spawn(async move {
                            let prestador = evento.prestador.clone();
                            let resultado = verificar_evento(banco, c, prestador).await;
                            (evento, resultado)
                        }));
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        enviar(&mut socket, &json!({"evento":"recarregar"})).await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
            autorizado = async { pendente.as_mut().expect("há evento pendente").await }, if pendente.is_some() => {
                pendente = None;
                let (evento, autorizacao) = autorizado?;
                if escopo.as_ref() != Some(&evento.prestador) { continue; }
                if let Err(e) = autorizacao {
                    if e.tipo == "ServidorOcupado" || e.tipo == "RuntimeError" {
                        enviar(&mut socket, &json!({"evento":"recarregar"})).await?;
                    } else {
                        escopo = None;
                    }
                    continue;
                }
                let quadro = match evento.lote.linhas.as_deref() {
                    Some([linha]) => json!({"evento":"tomador_alterado", "linha":linha, "prestador":evento.prestador}),
                    Some(linhas) => json!({"evento":"tomadores_alterados", "linhas":linhas, "prestador":evento.prestador}),
                    None => json!({"evento":"recarregar"}),
                };
                enviar(&mut socket, &quadro).await?;
                debug(format_args!("conexao={} fase=evento linhas={} duracao_us={}", conexao.0,
                   evento.lote.linhas.as_ref().map_or(0, Vec::len), evento.lote.primeira.elapsed().as_micros()));
            }
        }
    }
}

async fn verificar_evento(
    estado: Arc<Estado>,
    conexao: Arc<Conexao>,
    prestador: String,
) -> Res<()> {
    let vaga = Arc::clone(&estado.autorizacoes_eventos)
        .acquire_owned()
        .await
        .map_err(|_| Erro::runtime("Notificações indisponíveis."))?;
    tokio::task::spawn_blocking(move || {
        let _vaga = vaga;
        contexto_cliente::com_cliente(conexao.0, || pode_consultar(&estado, &prestador))
    })
    .await
    .map_err(|_| Erro::runtime("Notificações indisponíveis."))?
}

/// Um computador aguardando aprovação tenta de novo sozinho (a tela de acesso confere a rota a
/// cada minuto): a lista de operações registra o pedido uma vez a cada 10 minutos por
/// computador, sem encher a lista dos painéis.
fn registrar_pedido_de_acesso(credencial: &str, computador: &str) {
    const INTERVALO: Duration = Duration::from_secs(10 * 60);
    static ULTIMOS: OnceLock<Mutex<std::collections::HashMap<String, Instant>>> = OnceLock::new();
    let chave = if credencial.is_empty() { computador } else { credencial };
    {
        let mut ultimos = ULTIMOS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let agora = Instant::now();
        ultimos.retain(|_, quando| agora.duration_since(*quando) < INTERVALO);
        if ultimos.contains_key(chave) {
            return;
        }
        ultimos.insert(chave.to_owned(), agora);
    }
    operacoes::registrar("", computador, "", "pediu acesso e aguarda aprovação", false);
}

fn rejeitar(status: StatusCode) -> ErrorResponse {
    let mut resposta = ErrorResponse::new(None);
    *resposta.status_mut() = status;
    resposta
}

async fn enviar(socket: &mut Socket, resposta: &Value) -> Result<(), Falha> {
    timeout(
        ENVIO,
        socket.send(Message::Text(resposta.to_string().into())),
    )
    .await??;
    Ok(())
}

async fn executar_pedido(
    estado: Arc<Estado>,
    conexao: Arc<Conexao>,
    entrada: Entrada,
    sessao: Option<u32>,
    origem: &Origem,
) -> Value {
    if matches!(entrada.metodo, Metodo::Identidade) {
        debug(format_args!("conexao={} pedido={} metodo=identidade fase=execucao resultado=ok", conexao.0, entrada.id));
        return json!({"ok": {
            "base": estado.identidade_base,
            "protocolo": 1,
            "paginacao": estado.postgres.is_some(),
            "aplicativo": estado.postgres.is_none(),
            "emissao_piloto": estado.postgres.as_ref().is_some_and(BancoPostgres::emissao_piloto),
            "reservas_edicao": true,
        }});
    }
    if matches!(entrada.metodo, Metodo::Desconhecido) {
        debug(format_args!("conexao={} pedido={} metodo=desconhecido fase=execucao resultado=indisponivel", conexao.0, entrada.id));
        return despacho::envelope(Err(Erro::novo("OperacaoIndisponivel", "Esta operação está indisponível no servidor.")));
    }
    let inicio = Instant::now();
    let limite = match entrada.metodo {
        Metodo::Entrar | Metodo::Retomar => &estado.logins,
        Metodo::Salvar | Metodo::Excluir | Metodo::RegistrarEmissao => &estado.gravacoes,
        _ => &estado.consultas,
    };
    let Ok(Ok(vaga)) = timeout(
        Duration::from_millis(750),
        Arc::clone(limite).acquire_owned(),
    )
    .await
    else {
        debug(format_args!(
            "conexao={} pedido={} metodo={} fase=fila resultado=ocupado",
            conexao.0,
            entrada.id,
            entrada.metodo.nome()
        ));
        return despacho::envelope(Err(Erro::novo(
            "ServidorOcupado",
            "Servidor ocupado. Aguarde e tente novamente.",
        )));
    };
    let id = conexao.0;
    let pedido = entrada.id;
    let metodo = entrada.metodo.nome();
    let origem = origem.clone();
    let resultado = tokio::task::spawn_blocking(move || {
        let _vaga = vaga;
        let entrada_metodo = entrada.metodo;
        let fila = inicio.elapsed().as_micros();
        let inicio = Instant::now();
        let prestador = matches!(entrada.metodo, Metodo::Salvar | Metodo::Excluir).then(|| {
            crate::texto::only_doc(despacho::texto_ou(&entrada.args, "prestador", ""))
        });
        // Mantém os avisos do mesmo documento na ordem das suas gravações.
        let _ordem = prestador.as_ref().filter(|_| estado.postgres.is_some()).map(|prestador| {
            let documento = entrada.args["tomador"].as_str()
                .or(entrada.args["form"]["documento"].as_str()).unwrap_or("");
            let chave = format!("{prestador}/{}", crate::texto::only_doc(documento));
            let indice = usize::from(sha256(chave.as_bytes())[0]) % estado.chaves_mutacao.len();
            estado.chaves_mutacao[indice].lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let resultado = contexto_cliente::com_cliente(conexao.0, || {
            let _atividade = sessao.map(|s| estado.sessoes.atividade(s, conexao.0, metodo)).transpose()?;
            if estado.postgres.is_some() {
                return executar(entrada, sessao, conexao.0, &estado, &origem);
            }
            despacho::com_acesso_interno(entrada.metodo.nome(), || executar(entrada, sessao, conexao.0, &estado, &origem))
        });
        if let Some(prestador) = &prestador {
            let rotulo = if matches!(entrada_metodo, Metodo::Salvar) {
                operacoes::Rotulo::novo("salvou um cliente", "salvar um cliente")
            } else {
                operacoes::Rotulo::novo("excluiu um cliente", "excluir um cliente")
            };
            anotar(id, &origem.computador, prestador, rotulo, resultado.is_err());
        }
        if let (Some(prestador), Ok(resposta)) = (prestador, &resultado) {
            publicar_alteracao(&estado, prestador, Some(resposta["linha"].clone()));
        }
        let classe = resultado.as_ref().err().map_or("ok", |erro| erro.tipo);
        debug(format_args!(
            "conexao={id} pedido={pedido} metodo={metodo} fase=execucao fila_us={fila} operacao_us={} resultado={classe}",
            inicio.elapsed().as_micros()
        ));
        resultado
    }).await;
    despacho::envelope(
        resultado.unwrap_or_else(|_| Err(Erro::runtime("Falha interna no servidor."))),
    )
}

fn pode_consultar(estado: &Estado, prestador: &str) -> Res<()> {
    match &estado.postgres {
        Some(pg) => pg.pode_consultar(prestador),
        None => permissoes::autorizar_tomador_remoto(prestador, None),
    }
}

fn pode_alterar(estado: &Estado, prestador: &str, regra: &str) -> Res<()> {
    match &estado.postgres {
        Some(pg) => pg.pode_alterar(prestador, regra),
        None => permissoes::autorizar_tomador_remoto(prestador, Some(regra)),
    }
}

fn executar(entrada: Entrada, sessao: Option<u32>, conexao: u32, estado: &Estado, origem: &Origem) -> Res<Value> {
    let a = &entrada.args;
    if matches!(entrada.metodo, Metodo::Retomar) && sessao.is_none() {
        return estado.retomar(conexao, &origem.cliente, &origem.dispositivo, despacho::texto(a, "token")?);
    }
    if matches!(entrada.metodo, Metodo::Entrar) {
        if sessao.is_some() {
            return Err(Erro::valor("Esta conexão já está autenticada."));
        }
        let login = despacho::texto(a, "login")?;
        let senha = despacho::texto(a, "senha")?;
        if login.len() > 64 || senha.len() > 1024 {
            return Err(Erro::valor("Credenciais inválidas."));
        }
        if let Some(pg) = &estado.postgres {
            let usuario = pg.entrar(login, senha)?;
            permissoes::definir_sessao(Some(&usuario))?;
            return estado.emitir_retomada(conexao, &origem.cliente, &origem.dispositivo, &usuario);
        }
        if let Some(chave) = estado.chave_validada.get() {
            banco::preparar_sessao_servidor(&chave.chave, &chave.sal);
        }
        // Cada sessão continua autenticando a senha e o estado da conta no banco.
        let usuario = match crate::usuarios::entrar(login, senha) {
            Ok(Some(usuario)) => usuario,
            falha => {
                banco::trancar();
                return Err(falha
                    .err()
                    .unwrap_or_else(|| Erro::valor("Credenciais inválidas.")));
            }
        };
        if estado.chave_validada.get().is_none()
            && let Some((chave, sal)) = banco::chave_atual()
        {
            let _ = estado.chave_validada.set(ChaveValidada { chave, sal });
        }
        return estado.emitir_retomada(conexao, &origem.cliente, &origem.dispositivo, &usuario);
    }
    let Some(sessao) = sessao else {
        return Err(Erro::trancado("Entre no servidor para continuar."));
    };
    match entrada.metodo {
        Metodo::Prestadores => {
            if let Some(pg) = &estado.postgres {
                return pg.prestadores();
            }
            let operador = permissoes::operador_atual()?;
            let mut lista = cadastro::list_prestadores()?;
            if !operador.is_master() {
                let permitidos = crate::usuarios::prestadores_permitidos(&operador)?;
                lista.retain(|p| permitidos.contains(&p.documento));
            }
            return despacho::js(lista);
        }
        Metodo::Parar => { estado.sessoes.selecionar(sessao, None)?; return Ok(Value::Null); }
        Metodo::Sair => { estado.revogar(sessao); return Ok(Value::Null); }
        _ => {}
    }
    let prestador = crate::texto::only_doc(despacho::texto(a, "prestador")?);
    if matches!(entrada.metodo, Metodo::RegistrarEmissao | Metodo::ConsultarEmissao) {
        let pg = estado.postgres.as_ref().filter(|pg| pg.emissao_piloto())
            .ok_or_else(|| Erro::valor("O registro de emissão em homologação está indisponível."))?;
        return match entrada.metodo {
            Metodo::RegistrarEmissao => pg.registrar_emissao(&prestador, a),
            _ => pg.consultar_emissao(&prestador, a),
        };
    }
    if !matches!(
        entrada.metodo,
        Metodo::Salvar | Metodo::Excluir | Metodo::Listar | Metodo::LiberarEdicao
    ) {
        pode_consultar(estado, &prestador)?;
    }
    match entrada.metodo {
        Metodo::Listar => {
            if let Some(pg) = &estado.postgres {
                if let Some(valor) = a.get("limite") {
                    let limite = valor
                        .as_i64()
                        .filter(|v| (1..=100).contains(v))
                        .ok_or_else(|| {
                            Erro::valor("O tamanho da página deve estar entre 1 e 100.")
                        })?;
                    let depois = crate::texto::only_doc(despacho::texto_ou(a, "depois", ""));
                    return pg.pagina(&prestador, &depois, limite);
                }
                return pg.listar(&prestador);
            }
            let mut con = banco::conn()?;
            let leitura = con.transaction()?;
            permissoes::autorizar_tomador_remoto_em(&leitura, &prestador, None)?;
            despacho::js(cadastro::list_tomadores_em(&leitura, &prestador)?)
        }
        Metodo::Obter | Metodo::IniciarEdicao => {
            let tomador = crate::texto::only_doc(despacho::texto(a, "tomador")?);
            let recurso = Recurso::Tomador(prestador.clone(), tomador.clone());
            let ficha = if matches!(entrada.metodo, Metodo::IniciarEdicao) {
                pode_alterar(estado, &prestador, "clientes.editar")
                    .or_else(|_| pode_alterar(estado, &prestador, "clientes.excluir"))?;
                Some(estado.sessoes.reservar(sessao, recurso.clone())?)
            } else { None };
            let cadastro = match &estado.postgres {
                Some(pg) => pg.obter(&prestador, &tomador),
                None => cadastro::tomador_versionado(&prestador, &tomador).and_then(|registro| {
                    let (form, revisao) = registro.ok_or_else(|| Erro::nao_encontrado("Cadastro indisponível."))?;
                    Ok(json!({"form": form, "revisao": revisao}))
                }),
            };
            match (cadastro, ficha) {
                (Ok(mut dados), Some(ficha)) => { dados["reserva"] = json!(ficha); Ok(dados) }
                (Err(e), Some(ficha)) => { estado.sessoes.liberar(sessao, &recurso, Some(&ficha)); Err(e) }
                (dados, None) => dados,
            }
        }
        Metodo::LiberarEdicao => {
            let tomador = crate::texto::only_doc(despacho::texto(a, "tomador")?);
            let ficha = despacho::texto(a, "reserva")?;
            estado.sessoes.liberar(sessao, &Recurso::Tomador(prestador, tomador), Some(ficha));
            Ok(Value::Null)
        }
        Metodo::Salvar => {
            let revisao = match a.get("revisao") {
                Some(Value::Null) => None,
                Some(Value::String(revisao)) => Some(revisao.as_str()),
                _ => return Err(Erro::valor("Informe a revisão do cadastro.")),
            };
            let regra = if revisao.is_some() {
                "clientes.editar"
            } else {
                "clientes.adicionar"
            };
            let form: cadastro::TomadorForm =
                serde_json::from_value(a.get("form").cloned().unwrap_or(Value::Null))?;
            let documento = crate::texto::only_doc(&form.documento);
            let recurso = Recurso::Tomador(prestador.clone(), documento.clone());
            let ficha = a.get("reserva").map(|_| despacho::texto(a, "reserva")).transpose()?;
            pode_alterar(estado, &prestador, regra)?;
            estado.sessoes.conferir(sessao, &recurso, ficha)?;
            let revisao = match &estado.postgres {
                Some(pg) => pg.salvar(&prestador, &form, revisao),
                None => cadastro::salvar_tomador_versionado(&prestador, &form, revisao, |con| {
                    permissoes::autorizar_tomador_remoto_em(con, &prestador, Some(regra))
                }),
            };
            if revisao.is_ok() || ficha.is_none() { estado.sessoes.liberar(sessao, &recurso, ficha); }
            Ok(json!({
                "linha": {
                    "documento":documento,
                    "xNome":crate::texto::upper_text(&form.xNome),
                    "revisao":revisao?,
                },
            }))
        }
        Metodo::Excluir => {
            let tomador = despacho::texto(a, "tomador")?;
            let revisao = despacho::texto(a, "revisao")?;
            let documento = crate::texto::only_doc(tomador);
            let recurso = Recurso::Tomador(prestador.clone(), documento.clone());
            let ficha = a.get("reserva").map(|_| despacho::texto(a, "reserva")).transpose()?;
            pode_alterar(estado, &prestador, "clientes.excluir")?;
            estado.sessoes.conferir(sessao, &recurso, ficha)?;
            let resultado = match &estado.postgres {
                Some(pg) => pg.excluir(&prestador, tomador, revisao),
                None => {
                    cadastro::excluir_tomador_versionado(&prestador, tomador, revisao, |con| {
                        permissoes::autorizar_tomador_remoto_em(
                            con,
                            &prestador,
                            Some("clientes.excluir"),
                        )
                    })
                }
            };
            if resultado.is_ok() || ficha.is_none() { estado.sessoes.liberar(sessao, &recurso, ficha); }
            resultado?;
            Ok(json!({"linha": {
                "documento": documento,
                "removido": true,
            }}))
        }
        Metodo::Acompanhar => { estado.sessoes.selecionar(sessao, Some(&prestador))?; Ok(Value::Null) }
        _ => Err(Erro::valor("Operação indisponível.")),
    }
}
