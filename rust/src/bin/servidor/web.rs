//! Painel web: o mesmo painel do servidor, aberto no navegador, servido pelo próprio motor.
//!
//! - HTTPS na porta do painel web (o certificado do servidor ou o do domínio, ver
//!   `Acesso::tls_web`), com os arquivos do painel (`painel-web`, o `flutter build web`).
//! - `/ws`: WebSocket com o mesmo protocolo da ponte do painel local (`{"id": n, "acao": ...}`
//!   e as respostas `{"id": n, "ok": ...}` ou `{"id": n, "erro": "...", "tipo": "..."}`). Cada
//!   conexão tem o próprio login.
//! - `/baixar/<ficha>` entrega um backup feito pelo painel; `/enviar/<ficha>` recebe o backup a
//!   restaurar. As fichas são de uso único e saem de pedidos feitos com alguém no painel.
//!
//! Sem database configurado, criar ou escolher o database pede o código de instalação, que só
//! aparece no log do servidor (no contêiner, `docker logs`): quem abre o endereço não vira MASTER
//! só por chegar primeiro.
use std::{
    collections::HashMap,
    error::Error,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use openssl::ssl::{Ssl, SslAcceptor};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_openssl::SslStream;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        protocol::{Role, WebSocketConfig},
    },
};

use super::{
    config::{self, Config, PainelWeb},
    database,
    motor::{self, Motor},
};

type Canal = SslStream<TcpStream>;
type Resultado = Result<Value, Box<dyn Error + Send + Sync>>;

const LIMITE_CABECALHO: usize = 16 * 1024;
pub(super) const LIMITE_MENSAGEM: usize = 2 * 1024 * 1024;
/// Maior backup aceito no envio.
const LIMITE_ENVIO: u64 = 8 * 1024 * 1024 * 1024;
const PRAZO_HANDSHAKE: Duration = Duration::from_secs(10);
const PRAZO_OCIOSO: Duration = Duration::from_secs(60);
const VALIDADE_FICHA: Duration = Duration::from_secs(30 * 60);
const LIMITE_CONEXOES: usize = 64;

/// Erro com o tipo que o painel usa para decidir o que fazer (pedir a senha de nível 4 de novo,
/// voltar ao login).
#[derive(Debug)]
struct ErroTipado {
    tipo: String,
    mensagem: String,
}

impl std::fmt::Display for ErroTipado {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.mensagem)
    }
}

impl Error for ErroTipado {}

fn tipado(tipo: &str, mensagem: impl Into<String>) -> Box<dyn Error + Send + Sync> {
    Box::new(ErroTipado { tipo: tipo.to_owned(), mensagem: mensagem.into() })
}

fn erro(mensagem: impl Into<String>) -> Box<dyn Error + Send + Sync> {
    Box::new(io::Error::other(mensagem.into()))
}

// ------------------------------------------------------------------------------------------- //
// Fichas de download e envio, código de instalação e tentativas de login
// ------------------------------------------------------------------------------------------- //

struct Ficha {
    caminho: PathBuf,
    nome: String,
    criada: Instant,
    envio_iniciado: bool,
}

fn fichas() -> &'static Mutex<HashMap<String, Ficha>> {
    static FICHAS: OnceLock<Mutex<HashMap<String, Ficha>>> = OnceLock::new();
    FICHAS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn nova_ficha(caminho: PathBuf, nome: String) -> Result<String, Box<dyn Error + Send + Sync>> {
    let mut bytes = [0u8; 24];
    openssl::rand::rand_bytes(&mut bytes)?;
    let ficha = hex::encode(bytes);
    let mut todas = fichas().lock().unwrap_or_else(PoisonError::into_inner);
    // As vencidas saem (e o arquivo de um download que ninguém buscou).
    todas.retain(|_, f| {
        let viva = f.criada.elapsed() < VALIDADE_FICHA;
        if !viva {
            let _ = std::fs::remove_file(&f.caminho);
        }
        viva
    });
    if todas.len() >= LIMITE_CONEXOES {
        return Err(erro("Há muitos arquivos aguardando transferência. Tente mais tarde."));
    }
    todas.insert(ficha.clone(), Ficha { caminho, nome, criada: Instant::now(), envio_iniciado: false });
    Ok(ficha)
}

fn usar_ficha(ficha: &str, envio: bool) -> Option<Ficha> {
    let mut todas = fichas().lock().unwrap_or_else(PoisonError::into_inner);
    let f = todas.get(ficha)?;
    if f.criada.elapsed() >= VALIDADE_FICHA || f.nome.is_empty() != envio || (envio && !f.caminho.is_file()) {
        return None;
    }
    todas.remove(ficha)
}

fn abrir_envio(ficha: &str) -> Option<PathBuf> {
    let mut todas = fichas().lock().unwrap_or_else(PoisonError::into_inner);
    let f = todas.get_mut(ficha)?;
    if f.criada.elapsed() >= VALIDADE_FICHA || !f.nome.is_empty() || f.envio_iniciado {
        return None;
    }
    f.envio_iniciado = true;
    Some(f.caminho.clone())
}

/// Código da primeira configuração. Vale na execução atual e aparece na saída do processo.
pub(super) fn codigo_instalacao() -> Option<&'static str> {
    static CODIGO: OnceLock<Option<String>> = OnceLock::new();
    CODIGO.get_or_init(|| {
        let mut bytes = [0u8; 24];
        openssl::rand::rand_bytes(&mut bytes).ok()?;
        Some(hex::encode(bytes))
    }).as_deref()
}

fn instalacao_confere(informado: &str) -> bool {
    codigo_instalacao().is_some_and(|esperado| {
        informado.len() == esperado.len() && openssl::memcmp::eq(informado.as_bytes(), esperado.as_bytes())
    })
}

/// Logins recusados por endereço: depois de 5, o endereço espera um minuto.
fn tentativas() -> &'static Mutex<HashMap<IpAddr, (u32, Instant)>> {
    static TENTATIVAS: OnceLock<Mutex<HashMap<IpAddr, (u32, Instant)>>> = OnceLock::new();
    TENTATIVAS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn conferir_tentativas(ip: IpAddr) -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut todas = tentativas().lock().unwrap_or_else(PoisonError::into_inner);
    todas.retain(|_, (_, quando)| quando.elapsed() < Duration::from_secs(60));
    if todas.get(&ip).is_some_and(|(falhas, _)| *falhas >= 5) {
        return Err(erro("Muitas tentativas recusadas. Aguarde um minuto e tente de novo."));
    }
    Ok(())
}

fn anotar_tentativa(ip: IpAddr, aceita: bool) {
    let mut todas = tentativas().lock().unwrap_or_else(PoisonError::into_inner);
    if aceita {
        todas.remove(&ip);
    } else {
        let item = todas.entry(ip).or_insert((0, Instant::now()));
        item.0 += 1;
        item.1 = Instant::now();
    }
}

// ------------------------------------------------------------------------------------------- //
// HTTPS
// ------------------------------------------------------------------------------------------- //

/// O que o painel web está fazendo de verdade: onde escuta ou por que não conseguiu. O painel
/// local, o navegador e o terminal mostram isto, não só o que está configurado.
static ESCUTA: Mutex<Option<Result<(SocketAddr, &'static str), String>>> = Mutex::new(None);

pub(super) fn anotar_escuta(situacao: Option<Result<(SocketAddr, &'static str), String>>) {
    *ESCUTA.lock().unwrap_or_else(PoisonError::into_inner) = situacao;
}

/// A situação real do painel web, para o `estado` dos painéis.
pub(super) fn escuta_atual() -> Value {
    match &*ESCUTA.lock().unwrap_or_else(PoisonError::into_inner) {
        None => Value::Null,
        Some(Ok((endereco, alcance))) => json!({"endereco": endereco.to_string(), "alcance": alcance}),
        Some(Err(erro)) => json!({"erro": erro}),
    }
}

/// Onde o painel escuta, pelo endereço configurado:
/// - vazio, `localhost` ou um IP de loopback: só este computador;
/// - um IPv4 deste computador: só esse endereço;
/// - outro IPv4 (que chega por NAT ou roteador, como o IP público de uma VPS) ou um domínio:
///   todas as redes deste computador.
pub(super) fn escuta_do_endereco(endereco: &str) -> (Ipv4Addr, &'static str) {
    let endereco = endereco.trim().trim_end_matches('.');
    if endereco.is_empty() || endereco.eq_ignore_ascii_case("localhost") {
        return (Ipv4Addr::LOCALHOST, "só este computador");
    }
    match endereco.parse::<Ipv4Addr>() {
        Ok(ip) if ip.is_loopback() => (ip, "só este computador"),
        Ok(ip) if ip.is_unspecified() => (ip, "todas as redes deste computador"),
        // Só um endereço deste computador aceita um socket: o teste não abre porta nenhuma.
        Ok(ip) if std::net::UdpSocket::bind((ip, 0)).is_ok() => (ip, "só este endereço"),
        _ => (Ipv4Addr::UNSPECIFIED, "todas as redes deste computador"),
    }
}

/// O link do painel web: o endereço e a porta configurados, que são os mesmos em que ele escuta.
pub(super) fn link_painel(endereco: &str, porta: u16) -> String {
    let endereco = endereco.trim();
    let host = if endereco.is_empty() { "localhost" } else { endereco };
    format!("https://{host}:{porta}/")
}

pub(super) async fn servir(
    motor: Arc<Motor>,
    web: PainelWeb,
    tls: SslAcceptor,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (ip_escuta, alcance) = escuta_do_endereco(&web.endereco);
    // A porta ocupada por outro programa não derruba o painel de vez: ele tenta de novo, e os
    // painéis mostram o motivo enquanto isso.
    let escuta = loop {
        match TcpListener::bind((ip_escuta, web.porta)).await {
            Ok(escuta) => break escuta,
            Err(e) => {
                let mensagem = if e.kind() == io::ErrorKind::AddrInUse {
                    format!("A porta {} está em uso por outro programa.", web.porta)
                } else if e.kind() == io::ErrorKind::PermissionDenied {
                    format!("Sem permissão para usar a porta {} neste computador.", web.porta)
                } else {
                    format!("Não foi possível escutar em {ip_escuta}:{}: {e}", web.porta)
                };
                nucleo::registro::erro("servidor", &format!("painel_web=falhou {mensagem}"));
                eprintln!("Painel web: {mensagem} Nova tentativa em 15 segundos.");
                anotar_escuta(Some(Err(format!("{mensagem} Nova tentativa em 15 segundos."))));
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
    };
    let local = escuta.local_addr()?;
    anotar_escuta(Some(Ok((local, alcance))));
    nucleo::registro::info("servidor", &format!("painel_web=ouvindo endereco={local}"));
    let link = link_painel(&web.endereco, web.porta);
    if Config::ler().is_ok_and(|c| c.raiz.as_deref().is_none_or(|r| !config::existe_database(r)))
        && let Some(codigo) = codigo_instalacao()
    {
        eprintln!("Primeira configuração pelo navegador: {link}#instalacao={codigo}");
        if cfg!(not(windows)) {
            eprintln!("Sem navegador? Configure pelo terminal: docker compose exec baiacu baiacu-painel");
        }
    } else {
        eprintln!("Painel web: {link}");
    }
    eprintln!("Painel web escutando em {local} ({alcance}).");
    let tls = Arc::new(tls);
    let vagas = Arc::new(tokio::sync::Semaphore::new(LIMITE_CONEXOES));
    loop {
        let (tcp, origem) = escuta.accept().await?;
        let Ok(vaga) = Arc::clone(&vagas).try_acquire_owned() else {
            continue;
        };
        let (motor, tls) = (Arc::clone(&motor), Arc::clone(&tls));
        tokio::spawn(async move {
            let _vaga = vaga;
            if let Err(e) = atender_conexao(tcp, origem, motor, tls).await
                && nucleo::registro::debug_ativo()
            {
                nucleo::registro::info("servidor", &format!("painel_web=conexao_encerrada {e}"));
            }
        });
    }
}

async fn atender_conexao(
    tcp: TcpStream,
    origem: SocketAddr,
    motor: Arc<Motor>,
    tls: Arc<SslAcceptor>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let _ = tcp.set_nodelay(true);
    let mut canal = timeout(PRAZO_HANDSHAKE, async {
        let mut canal = SslStream::new(Ssl::new(tls.context())?, tcp)?;
        Pin::new(&mut canal).accept().await.map_err(|e| erro(e.to_string()))?;
        Ok::<_, Box<dyn Error + Send + Sync>>(canal)
    })
    .await
    .map_err(|_| erro("TLS sem resposta"))??;
    // Uma conexão atende vários pedidos seguidos (os arquivos do painel).
    loop {
        let Some((pedido, sobra)) = ler_cabecalho(&mut canal).await? else {
            return Ok(());
        };
        let fechar = pedido.metodo == "POST"
            || pedido.cabecalho("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
        match (pedido.metodo.as_str(), pedido.caminho.as_str()) {
            ("GET", "/ws") => return websocket(canal, &pedido, origem.ip(), motor).await,
            ("GET", caminho) if caminho.starts_with("/baixar/") => {
                baixar(&mut canal, &caminho["/baixar/".len()..]).await?;
            }
            ("POST", caminho) if caminho.starts_with("/enviar/") => {
                enviar(&mut canal, &caminho["/enviar/".len()..], &pedido, sobra).await?;
            }
            ("GET" | "HEAD", caminho) => {
                arquivo(&mut canal, caminho, &pedido).await?;
            }
            _ => responder(&mut canal, 405, "text/plain; charset=utf-8", b"Metodo nao aceito.", &[]).await?,
        }
        if fechar {
            return Ok(());
        }
    }
}

struct Pedido {
    metodo: String,
    caminho: String,
    cabecalhos: Vec<(String, String)>,
}

impl Pedido {
    fn cabecalho(&self, nome: &str) -> Option<&str> {
        self.cabecalhos.iter().find(|(n, _)| n == nome).map(|(_, v)| v.as_str())
    }
}

/// Lê o cabeçalho de um pedido HTTP. Devolve também o que já chegou do corpo.
async fn ler_cabecalho<C: AsyncRead + Unpin>(
    canal: &mut C,
) -> Result<Option<(Pedido, Vec<u8>)>, Box<dyn Error + Send + Sync>> {
    let mut lido = Vec::with_capacity(1024);
    let mut parte = [0u8; 4096];
    let fim = loop {
        if let Some(fim) = lido.windows(4).position(|j| j == b"\r\n\r\n") {
            break fim;
        }
        if lido.len() > LIMITE_CABECALHO {
            return Err(erro("cabeçalho grande demais"));
        }
        let n = match timeout(PRAZO_OCIOSO, canal.read(&mut parte)).await {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => return Ok(None),
        };
        if n == 0 {
            return Ok(None);
        }
        lido.extend_from_slice(&parte[..n]);
    };
    let texto = std::str::from_utf8(&lido[..fim]).map_err(|_| erro("cabeçalho inválido"))?;
    let mut linhas = texto.split("\r\n");
    let primeira = linhas.next().unwrap_or_default();
    let mut partes = primeira.split(' ');
    let (Some(metodo), Some(alvo)) = (partes.next(), partes.next()) else {
        return Err(erro("pedido inválido"));
    };
    let caminho = alvo.split(['?', '#']).next().unwrap_or("/").to_owned();
    let cabecalhos = linhas
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let sobra = lido[fim + 4..].to_vec();
    Ok(Some((Pedido { metodo: metodo.to_owned(), caminho, cabecalhos }, sobra)))
}

async fn responder<C: AsyncWrite + Unpin>(
    canal: &mut C,
    status: u16,
    tipo: &str,
    corpo: &[u8],
    extras: &[(&str, String)],
) -> io::Result<()> {
    cabecalho_resposta(canal, status, tipo, corpo.len() as u64, extras).await?;
    canal.write_all(corpo).await?;
    canal.flush().await
}

async fn cabecalho_resposta<C: AsyncWrite + Unpin>(
    canal: &mut C,
    status: u16,
    tipo: &str,
    tamanho: u64,
    extras: &[(&str, String)],
) -> io::Result<()> {
    let texto = match status {
        200 => "OK",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let mut cabecalho = format!(
        "HTTP/1.1 {status} {texto}\r\nContent-Type: {tipo}\r\nContent-Length: {}\r\n\
         Cache-Control: no-cache\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\nStrict-Transport-Security: max-age=31536000\r\n",
        tamanho
    );
    for (nome, valor) in extras {
        cabecalho.push_str(&format!("{nome}: {valor}\r\n"));
    }
    cabecalho.push_str("\r\n");
    canal.write_all(cabecalho.as_bytes()).await
}

fn tipo_do_arquivo(caminho: &Path) -> &'static str {
    match caminho.extension().and_then(|e| e.to_str()).unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Cabeçalhos de todos os arquivos do painel. O isolamento de origem (COOP + COEP) deixa o
/// navegador desenhar o painel em outra linha de execução (Skwasm com vários threads): sem ele,
/// todo o desenho divide o tempo com a tela. O painel só carrega arquivos do próprio servidor.
const ISOLAMENTO: [(&str, &str); 3] = [
    ("Cross-Origin-Opener-Policy", "same-origin"),
    ("Cross-Origin-Embedder-Policy", "require-corp"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
];

/// Identifica a versão do arquivo entregue (tamanho e data de alteração), para o navegador
/// conferir com `If-None-Match` e reaproveitar o que já baixou.
fn etiqueta(dados: &std::fs::Metadata, comprimido: bool) -> String {
    let alterado = dados
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    format!("\"{:x}-{alterado:x}{}\"", dados.len(), if comprimido { "-gz" } else { "" })
}

/// O navegador aceita gzip (`Accept-Encoding`, sem `gzip;q=0`).
fn aceita_gzip(pedido: &Pedido) -> bool {
    pedido.cabecalho("accept-encoding").is_some_and(|aceitos| {
        aceitos.split(',').any(|item| {
            let mut partes = item.split(';').map(str::trim);
            partes.next().is_some_and(|nome| nome.eq_ignore_ascii_case("gzip"))
                && !partes.any(|p| p.replace(' ', "").eq_ignore_ascii_case("q=0"))
        })
    })
}

/// Os arquivos do painel. Nada fora da pasta do painel é entregue. Quando a compilação deixou a
/// cópia comprimida (`<arquivo>.gz`) e o navegador aceita, ela vai no lugar do original.
async fn arquivo<C: AsyncWrite + Unpin>(canal: &mut C, caminho: &str, pedido: &Pedido) -> io::Result<()> {
    let so_cabecalho = pedido.metodo == "HEAD";
    let Some(raiz) = config::pasta_painel_web().and_then(|p| p.canonicalize().ok()) else {
        return responder(
            canal,
            404,
            "text/plain; charset=utf-8",
            "O painel web não está instalado neste servidor.".as_bytes(),
            &[],
        )
        .await;
    };
    let relativo = match percent_decode(caminho.trim_start_matches('/')) {
        Some(r) if !r.split('/').any(|p| p == ".." || p.contains('\\') || p.contains('\0')) => r,
        _ => return responder(canal, 400, "text/plain; charset=utf-8", b"Caminho invalido.", &[]).await,
    };
    let mut alvo = raiz.join(if relativo.is_empty() { "index.html" } else { &relativo });
    if alvo.is_dir() {
        alvo = alvo.join("index.html");
    }
    let alvo = match alvo.canonicalize() {
        Ok(a) if a.starts_with(&raiz) && a.is_file() => a,
        _ => return responder(canal, 404, "text/plain; charset=utf-8", b"Nao encontrado.", &[]).await,
    };
    let tipo = tipo_do_arquivo(&alvo);
    if tipo == "application/octet-stream"
        && !matches!(alvo.extension().and_then(|e| e.to_str()), Some("bin"))
    {
        return responder(canal, 404, "text/plain; charset=utf-8", b"Nao encontrado.", &[]).await;
    }
    let mut extras: Vec<(&str, String)> =
        ISOLAMENTO.iter().map(|(nome, valor)| (*nome, (*valor).to_owned())).collect();
    extras.push(("Vary", "Accept-Encoding".to_owned()));
    let comprimido = if aceita_gzip(pedido) {
        let mut nome = alvo.clone().into_os_string();
        nome.push(".gz");
        let gz = PathBuf::from(nome);
        // A cópia comprimida também precisa estar dentro da pasta do painel.
        match gz.canonicalize() {
            Ok(gz) if gz.starts_with(&raiz) && gz.is_file() => Some(gz),
            _ => None,
        }
    } else {
        None
    };
    let entregue = comprimido.as_deref().unwrap_or(&alvo);
    let mut arquivo = tokio::fs::File::open(entregue).await?;
    let dados = arquivo.metadata().await?;
    let versao = etiqueta(&dados, comprimido.is_some());
    extras.push(("ETag", versao.clone()));
    if comprimido.is_some() {
        extras.push(("Content-Encoding", "gzip".to_owned()));
    }
    let igual = pedido
        .cabecalho("if-none-match")
        .is_some_and(|pedidas| pedidas.split(',').any(|e| e.trim() == versao || e.trim() == "*"));
    if igual {
        // Sem corpo: o tamanho informado é o do arquivo que o navegador já tem.
        cabecalho_resposta(canal, 304, tipo, dados.len(), &extras).await?;
        return canal.flush().await;
    }
    cabecalho_resposta(canal, 200, tipo, dados.len(), &extras).await?;
    if !so_cabecalho {
        // Blocos do tamanho de um registro TLS: menos gravações para os arquivos grandes.
        let mut leitor = tokio::io::BufReader::with_capacity(64 * 1024, &mut arquivo);
        tokio::io::copy_buf(&mut leitor, canal).await?;
    }
    canal.flush().await
}

fn percent_decode(texto: &str) -> Option<String> {
    let bytes = texto.as_bytes();
    let mut saida = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = texto.get(i + 1..i + 3)?;
            saida.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            saida.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(saida).ok()
}

/// Entrega um backup feito pelo painel e apaga a cópia do servidor.
async fn baixar<C: AsyncWrite + Unpin>(canal: &mut C, ficha: &str) -> io::Result<()> {
    let Some(ficha) = usar_ficha(ficha, false) else {
        return responder(canal, 404, "text/plain; charset=utf-8", "Download vencido. Gere o arquivo de novo.".as_bytes(), &[]).await;
    };
    let resultado = async {
        let mut arquivo = tokio::fs::File::open(&ficha.caminho).await?;
        let nome = ficha.nome.replace(['"', '\\', '\r', '\n'], "_");
        let tipo = if nome.ends_with(".zip") { "application/zip" } else { "text/plain; charset=utf-8" };
        cabecalho_resposta(
            canal,
            200,
            tipo,
            arquivo.metadata().await?.len(),
            &[("Content-Disposition", format!("attachment; filename=\"{nome}\"")), ("Cache-Control", "no-store".to_owned())],
        ).await?;
        tokio::io::copy(&mut arquivo, canal).await?;
        canal.flush().await
    }.await;
    let _ = tokio::fs::remove_file(&ficha.caminho).await;
    resultado
}

/// Recebe o arquivo de um backup a restaurar, na ficha pedida pelo painel.
async fn enviar<C: AsyncRead + AsyncWrite + Unpin>(
    canal: &mut C,
    ficha: &str,
    pedido: &Pedido,
    sobra: Vec<u8>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let Some(destino) = abrir_envio(ficha) else {
        responder(canal, 403, "text/plain; charset=utf-8", b"Envio vencido.", &[]).await?;
        return Ok(());
    };
    let tamanho: u64 = pedido
        .cabecalho("content-length")
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| erro("tamanho ausente"))?;
    if tamanho > LIMITE_ENVIO {
        responder(canal, 413, "text/plain; charset=utf-8", b"Arquivo grande demais.", &[]).await?;
        return Ok(());
    }
    if let Some(pasta) = destino.parent() {
        tokio::fs::create_dir_all(pasta).await?;
    }
    let temporario = destino.with_extension("parcial");
    let resultado = async {
        let mut arquivo = tokio::fs::File::create(&temporario).await?;
        let inicio = sobra.len().min(tamanho as usize);
        arquivo.write_all(&sobra[..inicio]).await?;
        let mut faltam = tamanho - inicio as u64;
        let mut parte = vec![0u8; 64 * 1024];
        while faltam > 0 {
            let limite = (faltam as usize).min(parte.len());
            let n = timeout(PRAZO_OCIOSO, canal.read(&mut parte[..limite])).await
                .map_err(|_| erro("envio parado"))??;
            if n == 0 {
                return Err(erro("envio interrompido"));
            }
            arquivo.write_all(&parte[..n]).await?;
            faltam -= n as u64;
        }
        arquivo.sync_all().await?;
        drop(arquivo);
        tokio::fs::rename(&temporario, &destino).await?;
        Ok::<(), Box<dyn Error + Send + Sync>>(())
    }.await;
    if resultado.is_err() {
        let _ = tokio::fs::remove_file(&temporario).await;
    }
    resultado?;
    responder(canal, 200, "application/json", b"{\"ok\":true}", &[]).await?;
    Ok(())
}

// ------------------------------------------------------------------------------------------- //
// WebSocket do painel
// ------------------------------------------------------------------------------------------- //

/// Quem está nesta conexão do painel web.
pub(super) struct Sessao {
    usuario: Option<Value>,
    ip: IpAddr,
    terminal: bool,
}

impl Sessao {
    #[cfg(target_os = "linux")]
    pub(super) fn terminal() -> Self {
        Self { usuario: None, ip: Ipv4Addr::LOCALHOST.into(), terminal: true }
    }
}

pub(super) fn processar_pedido(pedido: Value, sessao: &Mutex<Sessao>, motor: &Motor) -> Value {
    let id = pedido["id"].clone();
    match serde_json::from_value::<Acao>(pedido) {
        Err(_) => json!({"id": id, "erro": "Pedido desconhecido."}),
        Ok(acao) => match atender(acao, sessao, motor) {
            Ok(valor) => json!({"id": id, "ok": valor}),
            Err(e) => match e.downcast_ref::<ErroTipado>() {
                Some(t) => json!({"id": id, "erro": t.mensagem, "tipo": t.tipo}),
                None => json!({"id": id, "erro": e.to_string()}),
            },
        },
    }
}

async fn websocket(
    mut canal: Canal,
    pedido: &Pedido,
    ip: IpAddr,
    motor: Arc<Motor>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let origem_valida = pedido.cabecalho("host").zip(pedido.cabecalho("origin"))
        .is_some_and(|(host, origem)| origem.eq_ignore_ascii_case(&format!("https://{host}")));
    if !origem_valida {
        responder(&mut canal, 403, "text/plain; charset=utf-8", b"Origem do painel invalida.", &[]).await?;
        return Ok(());
    }
    let chave = pedido.cabecalho("sec-websocket-key").ok_or_else(|| erro("sem chave"))?;
    if !pedido.cabecalho("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket")) {
        responder(&mut canal, 400, "text/plain; charset=utf-8", b"Use WebSocket.", &[]).await?;
        return Ok(());
    }
    let aceite = STANDARD.encode(openssl::sha::sha1(
        format!("{chave}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ));
    let resposta = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Accept: {aceite}\r\n\r\n"
    );
    canal.write_all(resposta.as_bytes()).await?;
    canal.flush().await?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(LIMITE_MENSAGEM))
        .max_frame_size(Some(LIMITE_MENSAGEM));
    let socket = WebSocketStream::from_raw_socket(canal, Role::Server, Some(config)).await;
    let mut socket = socket;
    let sessao = Arc::new(Mutex::new(Sessao { usuario: None, ip, terminal: false }));
    nucleo::registro::info("servidor", &format!("painel_web=conectado origem={ip}"));
    while let Ok(Some(mensagem)) = timeout(PRAZO_OCIOSO, socket.next()).await {
        let texto = match mensagem {
            Ok(Message::Text(texto)) => texto.to_string(),
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => continue,
        };
        let Ok(pedido) = serde_json::from_str::<Value>(&texto) else {
            continue;
        };
        let (motor, sessao) = (Arc::clone(&motor), Arc::clone(&sessao));
        let resposta = tokio::task::spawn_blocking(move || processar_pedido(pedido, &sessao, &motor)).await?;
        timeout(PRAZO_OCIOSO, socket.send(Message::Text(resposta.to_string().into()))).await??;
    }
    let quem = sessao.lock().unwrap_or_else(PoisonError::into_inner).usuario.clone();
    if let Some(u) = quem {
        nucleo::registro::info(
            "servidor",
            &format!("painel_web=saiu usuario={}", u["login"].as_str().unwrap_or_default()),
        );
    }
    Ok(())
}

#[derive(Deserialize)]
struct LinhaTela {
    #[serde(default)]
    nivel: String,
    msg: String,
}

/// Os pedidos do painel web: os mesmos da ponte do painel local, menos o que só existe no
/// Windows (parar, instalar ou atualizar o serviço, escolher pastas no Explorer).
#[derive(Deserialize)]
#[serde(tag = "acao", rename_all = "snake_case")]
enum Acao {
    Estado {
        #[serde(default)]
        desde: u64,
    },
    RegistrarTela { linhas: Vec<LinhaTela> },
    Entrar { login: String, senha: String },
    Sair,
    Autorizar { login: String, senha: String },
    RedefinirMaster {
        senha_mestra: String,
        nova_senha: String,
        #[serde(default)]
        novo_login: String,
        #[serde(default)]
        novo_nome: String,
    },
    Iniciar,
    InstalarServico,
    /// Parar e atualizar o serviço não existem pelo navegador (os campos do pedido são ignorados).
    Parar {},
    #[cfg(target_os = "linux")]
    PausarConexao { pausado: bool, autorizacao: String },
    Reiniciar { #[serde(default)] autorizacao: String },
    SelecionarDatabase {
        pasta: PathBuf,
        #[serde(default)]
        autorizacao: String,
        #[serde(default)]
        instalacao: String,
    },
    CriarDatabase {
        nome: String,
        login: String,
        senha: String,
        confirma: String,
        #[serde(default)]
        codigo: String,
        #[serde(default)]
        pasta: Option<PathBuf>,
        #[serde(default)]
        autorizacao: String,
        #[serde(default)]
        instalacao: String,
    },
    Porta { porta: u16, #[serde(default)] autorizacao: String },
    PainelWeb {
        ativo: bool,
        #[serde(default)]
        endereco: String,
        porta: u16,
        #[serde(default)]
        autorizacao: String,
    },
    Codigo,
    GerarCodigo { #[serde(default)] autorizacao: String },
    Aprovacao { ativa: bool, #[serde(default)] autorizacao: String },
    Liberar { computador: String, #[serde(default)] autorizacao: String },
    Bloquear { computador: String, #[serde(default)] autorizacao: String },
    Excluir { computador: String, #[serde(default)] autorizacao: String },
    VerificarAtualizacao,
    Atualizar {},
    DefinirRegras { regras: Value, #[serde(default)] autorizacao: String },
    Logs,
    BaixarLog { painel: bool, autorizacao: String },
    ConfigurarLogs {
        max_mb: u64,
        dias: u32,
        mascarar: bool,
        #[serde(default)]
        nivel: Option<String>,
        #[serde(default)]
        autorizacao: String,
    },
    ConferirNotas { login: String, senha: String },
    FazerBackup { login: String, senha: String, partes: Vec<String> },
    /// Uma ficha para enviar o arquivo do backup a restaurar (`POST /enviar/<ficha>`).
    PrepararEnvio { login: String, senha: String },
    RestaurarBackup {
        login: String,
        senha: String,
        /// A ficha do envio.
        arquivo: String,
        senha_mestra: String,
        partes: Vec<String>,
    },
    TrocarSenhaMestra { login: String, senha: String },
}

/// Repassa ao motor e devolve o `ok` da resposta.
fn repassar(motor: &Motor, pedido: Value) -> Resultado {
    let resposta = motor.pedir(&pedido);
    match resposta.get("ok") {
        Some(valor) => Ok(valor.clone()),
        None => {
            let mensagem = resposta["erro"].as_str().unwrap_or("O servidor não concluiu o pedido.").to_owned();
            Err(match resposta["tipo"].as_str() {
                Some(tipo) if !tipo.is_empty() => tipado(tipo, mensagem),
                _ => erro(mensagem),
            })
        }
    }
}

fn so_no_windows() -> Box<dyn Error + Send + Sync> {
    if cfg!(windows) {
        erro("Pelo navegador isto não está disponível: use o painel do Baiacu NFS-e Server no computador do servidor.")
    } else {
        erro("No contêiner, isto é feito pelo Docker: para atualizar, extraia o pacote da versão nova na pasta do servidor e rode sh instalar.sh; para reiniciar, docker compose restart.")
    }
}

/// Uma operação demorada ou que mexe no database de cada vez.
fn exclusiva() -> Result<std::sync::MutexGuard<'static, ()>, Box<dyn Error + Send + Sync>> {
    static VEZ: Mutex<()> = Mutex::new(());
    VEZ.try_lock().map_err(|_| erro("Aguarde a operação em andamento terminar."))
}

fn configurado() -> bool {
    Config::ler().is_ok_and(|c| c.raiz.is_some())
}

fn atender(acao: Acao, sessao: &Mutex<Sessao>, motor: &Motor) -> Resultado {
    let (logado, ip, terminal) = {
        let dados = sessao.lock().unwrap_or_else(PoisonError::into_inner);
        (dados.usuario.clone(), dados.ip, dados.terminal)
    };
    let livre = matches!(
        acao,
        Acao::Estado { .. }
            | Acao::Entrar { .. }
            | Acao::RedefinirMaster { .. }
            | Acao::SelecionarDatabase { .. }
            | Acao::CriarDatabase { .. }
            | Acao::VerificarAtualizacao
    );
    if !livre && logado.is_none() {
        return Err(tipado("Login", "Entre no painel do servidor para continuar."));
    }
    // A confirmação de nível 4 (quem confirmou).
    let confirmado = |autorizacao: &str| -> Result<String, Box<dyn Error + Send + Sync>> {
        if logado.is_none() {
            return Err(tipado("Login", "Entre no painel do servidor para continuar."));
        }
        let r = repassar(motor, json!({"acao": "conferir_autorizacao", "autorizacao": autorizacao}))?;
        Ok(r["login"].as_str().unwrap_or_default().to_owned())
    };
    // Sem database que abra, criar ou escolher o database pede o código de instalação no
    // navegador; com ele, é uma alteração como as outras. O painel de terminal não pede o
    // código: o socket dele fica na pasta de dados (0600, do usuário do contêiner), e quem
    // chega nele (docker compose exec) já administra o Docker do servidor.
    let pode_configurar = |autorizacao: &str, instalacao: &str| -> Result<String, Box<dyn Error + Send + Sync>> {
        let database_ok = configurado()
            && repassar(motor, json!({"acao": "database_disponivel"}))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        if database_ok {
            return confirmado(autorizacao);
        }
        if terminal || instalacao_confere(instalacao.trim()) {
            return Ok(String::new());
        }
        Err(erro("Para a primeira configuração pelo navegador, abra o endereço com o código de instalação que aparece no log do servidor (no contêiner: docker compose logs baiacu)."))
    };
    let registrar = |quem: &str, evento: &str| {
        let painel = if terminal { "painel_terminal" } else { "painel_web" };
        if quem.is_empty() {
            nucleo::registro::info("servidor", &format!("{painel}={evento}"));
        } else {
            nucleo::registro::info("servidor", &format!("{painel}={evento} usuario={quem}"));
        }
    };
    match acao {
        Acao::Estado { desde } if terminal && logado.is_none() => {
            let valor = estado(motor, None, desde);
            Ok(json!({
                "configurado": valor["configurado"],
                "database_ok": valor["database_ok"],
                "situacao": valor["situacao"],
            }))
        }
        Acao::Estado { desde } => Ok(estado(motor, logado, desde)),
        Acao::RegistrarTela { linhas } => {
            let quem = logado.as_ref().and_then(|u| u["login"].as_str()).unwrap_or_default().to_owned();
            for linha in linhas.iter().take(500) {
                let msg = linha.msg.replace(['\r', '\n'], " ");
                if msg.trim().is_empty() {
                    continue;
                }
                let nivel = match linha.nivel.as_str() {
                    "warning" => nucleo::registro::Nivel::Warning,
                    "error" => nucleo::registro::Nivel::Error,
                    _ => nucleo::registro::Nivel::Info,
                };
                let msg = if quem.is_empty() { format!("[web] {msg}") } else { format!("[web {quem}] {msg}") };
                nucleo::registro::registrar("painel.tela", nivel, &msg);
            }
            Ok(Value::Null)
        }
        Acao::Entrar { login, senha } => {
            conferir_tentativas(ip)?;
            let resultado = repassar(motor, json!({"acao": "entrar", "login": login, "senha": senha}));
            anotar_tentativa(ip, resultado.is_ok());
            if resultado.is_err() {
                std::thread::sleep(Duration::from_secs(1));
            }
            let usuario = resultado?;
            if terminal && usuario["nivel"].as_i64() != Some(4) {
                return Err(tipado("Nivel4", "O painel de terminal exige um usuário de nível 4."));
            }
            sessao.lock().unwrap_or_else(PoisonError::into_inner).usuario = Some(usuario.clone());
            registrar(usuario["login"].as_str().unwrap_or_default(), &format!("entrou origem={ip}"));
            Ok(usuario)
        }
        Acao::Sair => {
            sessao.lock().unwrap_or_else(PoisonError::into_inner).usuario = None;
            Ok(Value::Null)
        }
        Acao::Autorizar { login, senha } => {
            conferir_tentativas(ip)?;
            let resultado = repassar(motor, json!({"acao": "autorizar", "login": login, "senha": senha}));
            anotar_tentativa(ip, resultado.is_ok());
            if resultado.is_err() {
                std::thread::sleep(Duration::from_secs(1));
            }
            resultado
        }
        Acao::RedefinirMaster { senha_mestra, nova_senha, novo_login, novo_nome } => {
            conferir_tentativas(ip)?;
            let resultado = repassar(motor, json!({
                "acao": "redefinir_master", "senha_mestra": senha_mestra, "nova_senha": nova_senha,
                "novo_login": novo_login, "novo_nome": novo_nome,
            }));
            anotar_tentativa(ip, resultado.is_ok());
            if resultado.is_err() {
                std::thread::sleep(Duration::from_secs(1));
            }
            resultado
        }
        Acao::Codigo => repassar(motor, json!({"acao": "codigo"})),
        Acao::GerarCodigo { autorizacao } => {
            repassar(motor, json!({"acao": "gerar_codigo", "autorizacao": autorizacao}))
        }
        Acao::Aprovacao { ativa, autorizacao } => {
            repassar(motor, json!({"acao": "aprovacao", "ativa": ativa, "autorizacao": autorizacao}))
        }
        Acao::Liberar { computador, autorizacao } => {
            repassar(motor, json!({"acao": "liberar", "id": computador, "autorizacao": autorizacao}))
        }
        Acao::Bloquear { computador, autorizacao } => {
            repassar(motor, json!({"acao": "bloquear", "id": computador, "autorizacao": autorizacao}))
        }
        Acao::Excluir { computador, autorizacao } => {
            repassar(motor, json!({"acao": "excluir", "id": computador, "autorizacao": autorizacao}))
        }
        Acao::DefinirRegras { regras, autorizacao } => repassar(
            motor,
            json!({"acao": "definir_regras", "regras": regras, "autorizacao": autorizacao}),
        ),
        Acao::Logs => repassar(motor, json!({"acao": "logs"})),
        Acao::BaixarLog { painel, autorizacao } => {
            confirmado(&autorizacao)?;
            let pasta = if painel && cfg!(windows) { config::logs_painel()? } else { config::logs()? };
            let arquivo = nucleo::registro::arquivos_de_log(&pasta).into_iter()
                .filter(|a| a.caminho.parent() == Some(pasta.as_path()))
                .filter(|a| std::fs::symlink_metadata(&a.caminho).is_ok_and(|m| m.file_type().is_file()))
                .max_by_key(|a| a.modificado)
                .ok_or_else(|| erro("Ainda não há logs disponíveis."))?;
            let caminho = arquivo.caminho;
            if terminal {
                return Ok(json!({"arquivo": caminho}));
            }
            let nome = caminho.file_name().and_then(|n| n.to_str())
                .ok_or_else(|| erro("O nome do arquivo de log é inválido."))?.to_owned();
            let destino = config::dados()?.join("backup");
            std::fs::create_dir_all(&destino)?;
            let mut copia = tempfile::NamedTempFile::new_in(destino)?;
            std::io::copy(&mut std::fs::File::open(caminho)?, &mut copia)?;
            let (_, caminho) = copia.keep()?;
            let ficha = nova_ficha(caminho.clone(), nome).inspect_err(|_| {
                let _ = std::fs::remove_file(caminho);
            })?;
            Ok(json!({"baixar": format!("/baixar/{ficha}")}))
        }
        Acao::ConfigurarLogs { max_mb, dias, mascarar, nivel, autorizacao } => repassar(
            motor,
            json!({
                "acao": "configurar_logs", "max_mb": max_mb, "dias": dias, "mascarar": mascarar,
                "nivel": nivel, "autorizacao": autorizacao,
            }),
        ),
        Acao::ConferirNotas { login, senha } => {
            let _vez = exclusiva()?;
            repassar(motor, json!({"acao": "conferir_notas", "login": login, "senha": senha}))
        }
        Acao::FazerBackup { login, senha, partes } => {
            let _vez = exclusiva()?;
            let mut valor = repassar(
                motor,
                json!({"acao": "fazer_backup", "login": login, "senha": senha, "partes": partes}),
            )?;
            let caminho = PathBuf::from(valor["arquivo"].as_str().unwrap_or_default());
            if !caminho.is_file() {
                return Err(erro("O servidor não gerou o arquivo do backup."));
            }
            if terminal {
                return Ok(valor);
            }
            let nome = format!(
                "backup-baiacu-server-{}.zip",
                chrono::Local::now().format("%Y%m%d-%H%M%S")
            );
            let ficha = nova_ficha(caminho.clone(), nome.clone()).inspect_err(|_| {
                let _ = std::fs::remove_file(caminho);
            })?;
            valor["baixar"] = json!(format!("/baixar/{ficha}"));
            valor["arquivo"] = json!(nome);
            Ok(valor)
        }
        Acao::PrepararEnvio { login, senha } => {
            conferir_tentativas(ip)?;
            let resultado = repassar(motor, json!({"acao": "autorizar", "login": login, "senha": senha}));
            anotar_tentativa(ip, resultado.is_ok());
            resultado?;
            let mut bytes = [0u8; 16];
            openssl::rand::rand_bytes(&mut bytes)?;
            let destino = config::dados()?.join("backup").join(format!("envio-{}.zip", hex::encode(bytes)));
            let ficha = nova_ficha(destino, String::new())?;
            Ok(json!({"enviar": format!("/enviar/{ficha}"), "ficha": ficha}))
        }
        Acao::RestaurarBackup { login, senha, arquivo, senha_mestra, partes } => {
            let _vez = exclusiva()?;
            let caminho = if terminal {
                let caminho = Path::new(&arquivo).canonicalize()
                    .map_err(|_| erro("O arquivo do backup está indisponível."))?;
                exigir_pasta_do_servidor(&caminho)?;
                if !caminho.extension().and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                {
                    return Err(erro("Escolha um arquivo ZIP dentro da pasta de dados."));
                }
                caminho
            } else {
                usar_ficha(&arquivo, true)
                    .ok_or_else(|| erro("O arquivo do backup não chegou ao servidor. Escolha o arquivo de novo."))?
                    .caminho
            };
            if !caminho.is_file() {
                return Err(erro("O arquivo do backup não chegou ao servidor. Escolha o arquivo de novo."));
            }
            let resultado = repassar(motor, json!({
                "acao": "restaurar_backup", "login": login, "senha": senha,
                "arquivo": caminho, "senha_mestra": senha_mestra, "partes": partes,
            }));
            if !terminal {
                let _ = std::fs::remove_file(&caminho);
            }
            let mut valor = resultado?;
            // Os usuários agora são os do backup: quem estava no painel entra de novo, e o motor
            // reinicia (as sessões abertas usavam a chave antiga).
            sessao.lock().unwrap_or_else(PoisonError::into_inner).usuario = None;
            registrar(&login, "backup_restaurado");
            motor.reiniciar();
            valor["aviso"] = json!("O servidor está reiniciando. Entre de novo em alguns segundos.");
            Ok(valor)
        }
        Acao::TrocarSenhaMestra { login, senha } => {
            let _vez = exclusiva()?;
            let mut valor = repassar(motor, json!({"acao": "trocar_senha_mestra", "login": login, "senha": senha}))?;
            registrar(&login, "senha_mestra_trocada");
            motor.reiniciar();
            valor["aviso"] = json!("O servidor está reiniciando. Entre de novo em alguns segundos.");
            Ok(valor)
        }
        Acao::Iniciar => Ok(Value::Null),
        Acao::InstalarServico | Acao::Parar {} | Acao::Atualizar {} => Err(so_no_windows()),
        #[cfg(target_os = "linux")]
        Acao::PausarConexao { pausado, autorizacao } => {
            if !terminal {
                return Err(erro("Para pausar ou retomar a conexão do servidor, use o painel de terminal (baiacu-painel)."));
            }
            let quem = confirmado(&autorizacao)?;
            let _vez = exclusiva()?;
            let mut configuracao = Config::ler()?;
            if configuracao.conexao_pausada == pausado {
                return Ok(json!({"alterado": false}));
            }
            configuracao.conexao_pausada = pausado;
            configuracao.gravar()?;
            let evento = if pausado { "conexao_pausada" } else { "conexao_retomada" };
            registrar(&quem, evento);
            motor.reiniciar();
            Ok(json!({"alterado": true, "aviso": "O contêiner está reiniciando para aplicar a alteração."}))
        }
        // No Docker, o servidor procura a versão nova e mostra como atualizar (ele não se troca
        // sozinho). Sem login, só a última consulta guardada.
        #[cfg(not(windows))]
        Acao::VerificarAtualizacao => {
            let valor = if logado.is_some() {
                super::aviso_atualizacao::verificar(true).map_err(erro)?
            } else {
                super::aviso_atualizacao::ultima().unwrap_or(Value::Null)
            };
            Ok(valor)
        }
        #[cfg(windows)]
        Acao::VerificarAtualizacao => Ok(json!({
            "disponivel": false,
            "atual": nucleo::atualizacao::VERSAO,
            "web": true,
        })),
        Acao::Reiniciar { autorizacao } => {
            let quem = confirmado(&autorizacao)?;
            registrar(&quem, "servico_reiniciado");
            motor::painel_fez(&quem, "reiniciou o servidor".to_owned());
            motor.reiniciar();
            Ok(Value::Null)
        }
        Acao::Porta { porta, autorizacao } => {
            if porta == 0 {
                return Err(erro("Informe uma porta entre 1 e 65535."));
            }
            let quem = confirmado(&autorizacao)?;
            let _vez = exclusiva()?;
            let mut configuracao = Config::ler()?;
            if configuracao.painel_web().ativo && configuracao.painel_web().porta == porta {
                return Err(erro("Esta porta é a do painel web. Escolha outra."));
            }
            configuracao.porta = porta;
            configuracao.gravar()?;
            registrar(&quem, &format!("porta_alterada porta={porta}"));
            motor::painel_fez(&quem, format!("mudou a porta do servidor para {porta}"));
            motor.reiniciar();
            Ok(Value::Null)
        }
        Acao::PainelWeb { ativo, endereco, porta, autorizacao } => {
            let quem = confirmado(&autorizacao)?;
            let _vez = exclusiva()?;
            let valor = mudar_painel_web(ativo, &endereco, porta, terminal)?;
            registrar(&quem, &format!("painel_web={} porta={porta}", if ativo { "ligado" } else { "desligado" }));
            motor::painel_fez(&quem, if ativo {
                "alterou o painel web".to_owned()
            } else {
                "desligou o painel web".to_owned()
            });
            motor.reiniciar();
            Ok(valor)
        }
        Acao::SelecionarDatabase { pasta, autorizacao, instalacao } => {
            let _vez = exclusiva()?;
            let quem = pode_configurar(&autorizacao, &instalacao)?;
            let conferido = database::em_processo(&json!({"acao": "conferir", "pasta": pasta}))
                .map_err(|e| erro(e.to_string()))?;
            let raiz = PathBuf::from(conferido["raiz"].as_str().unwrap_or_default());
            exigir_pasta_do_servidor(&raiz)?;
            let mut configuracao = Config::ler()?;
            configuracao.raiz = Some(raiz.clone());
            configuracao.gravar()?;
            registrar(&quem, "database_selecionado");
            sessao.lock().unwrap_or_else(PoisonError::into_inner).usuario = None;
            motor.reiniciar();
            Ok(json!({"database": raiz.join("database"), "aviso": "O servidor está reiniciando com o database escolhido."}))
        }
        Acao::CriarDatabase { nome, login, senha, confirma, codigo, pasta, autorizacao, instalacao } => {
            let _vez = exclusiva()?;
            let quem = pode_configurar(&autorizacao, &instalacao)?;
            let codigo = database::conferir_master(&nome, &login, &senha, &confirma, &codigo)
                .map_err(|e| erro(e.to_string()))?;
            let raiz = match pasta {
                Some(pasta) => database::raiz_para_database_novo(&pasta).map_err(|e| erro(e.to_string()))?,
                None => {
                    let raiz = config::dados()?;
                    if config::existe_database(&raiz) {
                        return Err(erro(format!(
                            "Já existe um database em {}. Escolha outra pasta para o database novo.",
                            raiz.join("database").display()
                        )));
                    }
                    raiz
                }
            };
            exigir_pasta_do_servidor(&raiz)?;
            let criado = database::em_processo(&json!({
                "acao": "criar", "raiz": raiz, "nome": nome, "login": login, "senha": senha, "codigo": codigo,
            }))
            .map_err(|e| erro(e.to_string()))?;
            let senha_mestra = criado["senha_mestra"].as_str().unwrap_or_default().to_owned();
            let gravado = Config::ler().and_then(|mut c| {
                c.raiz = Some(raiz.clone());
                c.gravar()
            });
            if let Err(e) = gravado {
                let _ = database::em_processo(&json!({"acao": "desfazer", "raiz": raiz}));
                return Err(e.into());
            }
            registrar(&quem, "database_criado");
            // Quem acabou de criar a conta MASTER já está no painel (depois do reinício, entra
            // de novo com ela).
            sessao.lock().unwrap_or_else(PoisonError::into_inner).usuario = Some(json!({
                "login": login.trim().to_uppercase(),
                "nome": nome.trim().to_uppercase(),
                "nivel": 4,
            }));
            motor.reiniciar();
            Ok(json!({
                "senha_mestra": senha_mestra,
                "database": raiz.join("database"),
                "aviso": "O servidor está reiniciando com o database novo. Entre com a conta MASTER em alguns segundos.",
            }))
        }
    }
}

/// O motor só lê e grava o que a conta dele alcança. No Windows, a conta do serviço só tem a
/// pasta de dados do servidor (dar acesso a outra pasta pede um administrador: use o painel do
/// computador do servidor).
fn exigir_pasta_do_servidor(raiz: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    let dados = config::dados()?.canonicalize().map(config::caminho_comum)?;
    if !raiz.starts_with(dados) {
        return Err(erro(format!(
            "Pelo navegador, o database precisa ficar dentro de {}. Para outra pasta, use o painel do Baiacu NFS-e Server no computador do servidor.",
            config::dados()?.display()
        )));
    }
    Ok(())
}

fn mudar_painel_web(ativo: bool, endereco: &str, porta: u16, terminal: bool) -> Resultado {
    if !ativo && !terminal {
        return Err(erro("Desligue o Painel WEB pelo painel local ou pela configuração do servidor."));
    }
    let mut configuracao = Config::ler()?;
    configuracao.definir_painel_web(ativo, endereco, porta)?;
    Ok(json!({
        "painel_web": configuracao.painel_web(),
        "aviso": "O servidor está reiniciando. Confira o endereço de acesso e tente de novo em alguns segundos.",
    }))
}

/// O mesmo `estado` da ponte, a partir do motor em execução.
fn estado(motor: &Motor, logado: Option<Value>, desde: u64) -> Value {
    let configuracao = Config::ler().unwrap_or_default();
    let dados = config::dados().ok();
    let mut resposta = json!({
        "versao": nucleo::atualizacao::VERSAO,
        "logado": logado,
        "configurado": configuracao.raiz.is_some(),
        "database": configuracao.raiz.as_ref().map(|raiz| raiz.join("database")),
        "pasta_padrao": dados,
        "pasta_padrao_livre": dados.as_deref().is_none_or(|d| !config::existe_database(d)),
        "porta": configuracao.porta,
        "painel_web": configuracao.painel_web(),
        "logs": config::logs().ok(),
        "logs_painel": config::logs_painel().ok(),
        "nivel_log": nucleo::registro::nivel().chave(),
        "servico": "em_execucao",
        "web": true,
        "plataforma": if cfg!(windows) { "windows" } else { "linux" },
    });
    #[cfg(not(windows))]
    {
        resposta["atualizacao"] = super::aviso_atualizacao::ultima().unwrap_or(Value::Null);
    }
    match motor.tentar(&json!({"acao": "listar", "desde": desde})) {
        Some(servidor) => match servidor.get("ok").and_then(Value::as_object) {
            Some(dados) => {
                let restrito = logado.is_none() && configuracao.raiz.is_some();
                for (chave, valor) in dados {
                    if restrito && !matches!(chave.as_str(), "situacao" | "porta" | "database_ok") {
                        continue;
                    }
                    resposta[chave] = valor.clone();
                }
            }
            None => resposta["aviso"] = servidor["erro"].clone(),
        },
        // Uma operação demorada em andamento: só a situação, sem a lista.
        None => resposta["situacao"] = motor.situacao(),
    }
    resposta
}
