//! Aviso de versão nova do Baiacu NFS-e Server no Linux (Docker).
//!
//! O servidor não se atualiza sozinho: ele procura no GitHub, de tempos em tempos, a release
//! mais nova com o pacote Docker desta arquitetura (catálogo assinado, o mesmo do Windows) e os
//! painéis (web e terminal) mostram a versão nova com os comandos para atualizar. A última
//! consulta fica em `<dados>/atualizacao.json`: ela sobrevive aos reinícios do contêiner, e um
//! servidor que reinicia muitas vezes não consulta o GitHub a cada partida.
use std::{
    fs,
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use nucleo::atualizacao::{self, VERSAO};

use super::config;

const ARQUIVO: &str = "atualizacao.json";
/// Entre duas procuras automáticas.
const INTERVALO: u64 = 12 * 60 * 60;
/// "Procurar atualização" pelo painel reaproveita uma consulta destes últimos segundos (o
/// GitHub limita as consultas sem login a 60 por hora).
const RECENTE: u64 = 2 * 60;

static CONSULTA: Mutex<()> = Mutex::new(());

fn agora() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// O arquivo do catálogo com o pacote Docker desta arquitetura.
fn funcao() -> &'static str {
    if cfg!(target_arch = "aarch64") { "docker-arm64" } else { "docker-amd64" }
}

/// Dentro de um contêiner Docker? (Fora dele, os comandos do pacote não valem.)
fn no_docker() -> bool {
    std::path::Path::new("/.dockerenv").exists()
}

fn ler() -> Option<Value> {
    let texto = fs::read(config::dados().ok()?.join(ARQUIVO)).ok()?;
    serde_json::from_slice::<Value>(&texto).ok().filter(Value::is_object)
}

fn gravar(valor: &Value) {
    if let Ok(dados) = config::dados() {
        let destino = dados.join(ARQUIVO);
        let temporario = dados.join(format!("{ARQUIVO}.tmp"));
        if fs::write(&temporario, valor.to_string()).is_ok() {
            let _ = fs::rename(&temporario, &destino);
        }
    }
}

/// A última consulta, como os painéis mostram (`None`: nunca procurou nesta versão). Uma
/// consulta feita por uma versão anterior não vale: o servidor foi atualizado depois dela.
pub(super) fn ultima() -> Option<Value> {
    let mut valor = ler().filter(|v| v["atual"] == VERSAO)?;
    valor["docker"] = json!(no_docker());
    Some(valor)
}

/// Os comandos que atualizam o servidor, na pasta do compose.yaml: baixar o pacote, conferir a
/// impressão digital do catálogo assinado, extrair e instalar.
fn comandos(url: &str, pacote: &str, sha256: &str) -> Vec<String> {
    vec![
        format!("curl -fLO {url}"),
        format!("echo \"{sha256}  {pacote}\" | sha256sum -c"),
        format!("tar -xzf {pacote}"),
        "sh instalar.sh".to_owned(),
    ]
}

/// Procura versão nova. `pelo_painel`: alguém pediu agora (reaproveita só uma consulta de
/// segundos atrás); senão, é a procura automática, que só vai ao GitHub a cada [INTERVALO].
pub(super) fn verificar(pelo_painel: bool) -> Result<Value, String> {
    let _vez = CONSULTA.lock().unwrap_or_else(PoisonError::into_inner);
    let anterior = ler().filter(|v| v["atual"] == VERSAO);
    let idade = anterior
        .as_ref()
        .and_then(|v| v["tentativa_em"].as_u64())
        .map_or(u64::MAX, |t| agora().saturating_sub(t));
    if idade < if pelo_painel { RECENTE } else { INTERVALO } {
        return ultima().ok_or_else(|| "Sem consulta guardada.".to_owned());
    }
    let mut valor = anterior.clone().unwrap_or_else(|| json!({"atual": VERSAO}));
    valor["tentativa_em"] = json!(agora());
    match atualizacao::ultima_com(funcao(), VERSAO) {
        Ok(release) => {
            valor["consultado_em"] = json!(agora());
            valor["disponivel"] = json!(release.is_some());
            if let Some(obj) = valor.as_object_mut() {
                obj.remove("erro");
                for campo in ["versao", "pagina", "pacote", "tamanho", "comandos"] {
                    obj.remove(campo);
                }
            }
            if let Some(r) = release {
                let nova = anterior.as_ref().and_then(|v| v["versao"].as_str()) != Some(&r.versao);
                if nova {
                    nucleo::registro::info(
                        "servidor",
                        &format!("atualizacao=disponivel versao={} pacote={}", r.versao, r.setup.nome),
                    );
                }
                valor["versao"] = json!(r.versao);
                valor["pagina"] = json!(r.pagina);
                valor["pacote"] = json!(r.setup.nome);
                valor["tamanho"] = json!(r.setup.tamanho);
                valor["comandos"] = json!(comandos(&r.setup.url, &r.setup.nome, &r.setup.sha256));
            }
            gravar(&valor);
            Ok(ultima().unwrap_or(valor))
        }
        Err(e) => {
            nucleo::registro::info("servidor", &format!("atualizacao=procura_falhou {}", e.msg));
            valor["erro"] = json!(e.msg);
            gravar(&valor);
            if pelo_painel { Err(e.msg) } else { Ok(valor) }
        }
    }
}

/// A procura automática: um minuto depois da partida e, depois, a cada [INTERVALO] (contado
/// da última consulta, guardada na pasta de dados).
pub(super) fn iniciar() {
    let _ = thread::Builder::new().name("aviso-atualizacao".into()).spawn(|| {
        thread::sleep(Duration::from_secs(60));
        loop {
            let _ = verificar(false);
            thread::sleep(Duration::from_secs(30 * 60));
        }
    });
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn comandos_baixam_conferem_e_instalam() {
        let c = comandos("https://x/p.tar.gz", "p.tar.gz", "ab12");
        assert_eq!(c[0], "curl -fLO https://x/p.tar.gz");
        assert_eq!(c[1], "echo \"ab12  p.tar.gz\" | sha256sum -c");
        assert_eq!(c[2..], ["tar -xzf p.tar.gz", "sh instalar.sh"]);
    }
}
