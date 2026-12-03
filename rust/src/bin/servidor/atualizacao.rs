//! Atualização do Baiacu NFS-e Server pelo painel.
//!
//! Cada release do GitHub traz um catálogo assinado que diz o que ela atualiza; o arquivo
//! `servidor` dele é o instalador do servidor. O painel baixa esse instalador, confere a
//! impressão digital do catálogo e o roda em modo silencioso; ele para o serviço, troca os
//! arquivos na pasta já instalada e inicia o serviço de novo.
use std::{
    error::Error,
    io,
    os::windows::process::CommandExt,
    process::Command,
};

use serde_json::{Value, json};

use nucleo::atualizacao::{self, VERSAO};

use super::config;

type Resultado = Result<Value, Box<dyn Error>>;

pub(super) fn verificar() -> Resultado {
    let ultima =
        atualizacao::ultima_do_servidor(VERSAO).map_err(|erro| io::Error::other(erro.msg))?;
    Ok(match ultima {
        Some(release) => json!({
            "versao_atual": VERSAO,
            "versao": release.versao,
            "pagina": release.pagina,
            "tamanho": release.setup.tamanho,
            "disponivel": true,
        }),
        None => json!({"versao_atual": VERSAO, "disponivel": false}),
    })
}

pub(super) fn atualizar(versao: &str, progresso: &dyn Fn(&Value)) -> Resultado {
    let release = atualizacao::ultima_do_servidor(VERSAO)
        .map_err(|erro| io::Error::other(erro.msg))?
        .ok_or_else(|| {
            io::Error::other(format!("O servidor já está na versão mais recente ({VERSAO})."))
        })?;
    if release.versao != versao {
        return Err(io::Error::other("A última versão mudou. Procure atualizações de novo.").into());
    }
    let pasta = config::dados()?.join("atualizacao");
    // A trava fica até o instalador abrir: ninguém troca o arquivo conferido.
    let (instalador, _trava) = atualizacao::baixar_servidor(&release, &pasta, progresso)
        .map_err(|erro| io::Error::other(erro.msg))?;
    nucleo::registro::info("servidor", &format!("atualizacao=iniciada versao={}", release.versao));
    nucleo::registro::sincronizar();
    // O instalador fecha o painel, troca os arquivos, reinicia o serviço e abre o painel de novo.
    const DESVINCULADO: u32 = 0x0000_0008;
    const SEM_JANELA: u32 = 0x0800_0000;
    Command::new(&instalador)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/ABRIRPAINEL=1"])
        .creation_flags(DESVINCULADO | SEM_JANELA)
        .spawn()
        .map_err(|erro| io::Error::other(format!("Não foi possível abrir o instalador: {erro}")))?;
    Ok(json!({"versao": release.versao}))
}
