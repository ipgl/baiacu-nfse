//! Criar e conferir o database do servidor, para a ponte do painel do Windows e para o painel
//! web. O núcleo trabalha com uma pasta de dados por processo: o painel web, que roda dentro do
//! motor (que segura o database em uso), faz isso num processo à parte
//! (`baiacu-servidor --database`, com o pedido em JSON pela entrada padrão).
use std::{
    error::Error,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::{Value, json};

use super::config;

type Resultado<T> = Result<T, Box<dyn Error>>;

/// A pasta de dados do Baiacu instalado neste computador, que o serviço de dados dele usa.
#[cfg(windows)]
pub(super) fn dados_do_baiacu_local() -> Option<PathBuf> {
    let base = std::env::var_os("ProgramData")?;
    PathBuf::from(base).join("Baiacu NFS-e").canonicalize().ok().map(config::caminho_comum)
}

/// A pasta do servidor ou do Baiacu instalado que contém `raiz`, se houver.
#[cfg(windows)]
pub(super) fn pasta_de_programa_com(raiz: &Path) -> Option<PathBuf> {
    use baiacu_atualizador::pasta::{self, Produto};
    let servidor = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    let baiacu = [pasta::registrada(Produto::Baiacu), pasta::padrao(Produto::Baiacu)];
    let servidor_registrado = [pasta::registrada(Produto::Servidor), pasta::padrao(Produto::Servidor)];
    std::iter::once(servidor)
        .chain(baiacu)
        .chain(servidor_registrado)
        .flatten()
        .filter_map(|p| p.canonicalize().ok().map(config::caminho_comum))
        .find(|programa| raiz.starts_with(programa))
}

/// Recusa uma pasta que não pode guardar o database: dentro da pasta de um programa (instalar,
/// atualizar ou desinstalar mexe nela) ou a pasta de dados do Baiacu instalado.
fn conferir_local(raiz: &Path) -> Resultado<()> {
    #[cfg(windows)]
    {
        if dados_do_baiacu_local().is_some_and(|local| raiz.starts_with(local)) {
            return Err(io::Error::other(
                "Esta é a pasta de dados do Baiacu instalado neste computador. Escolha outra pasta para o database do servidor.",
            )
            .into());
        }
        if let Some(programa) = pasta_de_programa_com(raiz) {
            return Err(io::Error::other(format!(
                "O database não pode ficar dentro da pasta de um programa ({}): instalar, atualizar ou desinstalar mexe nessa pasta. Escolha outra pasta.",
                programa.display()
            ))
            .into());
        }
    }
    #[cfg(not(windows))]
    let _ = raiz;
    Ok(())
}

/// A pasta escolhida para um database novo: a que vai conter a pasta `database` (se a escolhida
/// já se chama database, a de cima). Ela é criada se ainda não existe.
pub(super) fn raiz_para_database_novo(pasta: &Path) -> Resultado<PathBuf> {
    let raiz = config::raiz_do_database(pasta).unwrap_or_else(|| pasta.to_path_buf());
    if !raiz.is_absolute() {
        return Err(io::Error::other("Escolha uma pasta deste computador para o database novo.").into());
    }
    std::fs::create_dir_all(&raiz).map_err(|_| {
        io::Error::other(format!("Não foi possível criar a pasta {}.", raiz.display()))
    })?;
    let raiz = raiz
        .canonicalize()
        .map(config::caminho_comum)
        .map_err(|_| io::Error::other("Não foi possível abrir a pasta escolhida."))?;
    if config::existe_database(&raiz) {
        return Err(io::Error::other(format!(
            "Já existe um database em {}. Escolha outra pasta para o database novo ou use Selecionar outro database para usar esse.",
            raiz.join("database").display()
        ))
        .into());
    }
    conferir_local(&raiz)?;
    Ok(raiz)
}

/// A raiz de um database que já existe, conferida (a pasta `database` com um dados.db do
/// Baiacu). Abre o arquivo: no painel web, roda num processo à parte.
pub(super) fn raiz_de_database_existente(pasta: &Path) -> Resultado<PathBuf> {
    let raiz = config::raiz_do_database(pasta)
        .ok_or_else(|| io::Error::other("Selecione a pasta chamada database."))?
        .canonicalize()
        .map(config::caminho_comum)
        .map_err(|_| io::Error::other("Não foi possível abrir a pasta escolhida."))?;
    if !config::existe_database(&raiz) {
        return Err(io::Error::other(
            "Esta pasta database não tem um banco do Baiacu (dados.db).",
        )
        .into());
    }
    #[cfg(windows)]
    if dados_do_baiacu_local().is_some_and(|local| local == raiz) {
        return Err(io::Error::other(
            "Este é o database do Baiacu instalado neste computador. Copie a pasta database para outro lugar e selecione a cópia.",
        )
        .into());
    }
    conferir_local(&raiz)?;
    nucleo::caminhos::definir_raiz(&raiz);
    if nucleo::banco::estado() != "cifrado" {
        return Err(io::Error::other("O arquivo dados.db desta pasta não é um banco do Baiacu.").into());
    }
    Ok(raiz)
}

/// Confere os dados da conta MASTER antes de criar qualquer coisa. Devolve o código de
/// autorização normalizado.
pub(super) fn conferir_master(
    nome: &str,
    login: &str,
    senha: &str,
    confirma: &str,
    codigo: &str,
) -> Resultado<String> {
    let mensagem = nucleo::usuarios::validar_credenciais_novas(login, senha, confirma, nome);
    if !mensagem.is_empty() {
        return Err(io::Error::other(mensagem).into());
    }
    if nome.trim().is_empty() {
        return Err(io::Error::other("Informe o nome do usuário.").into());
    }
    // Exatamente 2 letras ou números (sem acento nem símbolo); maiúsculas e minúsculas valem o
    // mesmo.
    let digitado = codigo.trim();
    let codigo = nucleo::usuarios::normalizar_codigo(digitado);
    if codigo.len() != nucleo::usuarios::CODIGO_TAM || digitado.chars().count() != codigo.len() {
        return Err(io::Error::other(
            "O código de autorização deve ter 2 letras ou números.",
        )
        .into());
    }
    Ok(codigo)
}

/// Cria o banco vazio em `raiz` com a conta MASTER e devolve a senha mestra. Sem a conta
/// completa, o banco recém-criado é desfeito.
pub(super) fn criar_banco(raiz: &Path, nome: &str, login: &str, senha: &str, codigo: &str) -> Resultado<String> {
    nucleo::caminhos::definir_raiz(raiz);
    let senha_mestra = nucleo::chaves::criar_banco().map_err(|erro| io::Error::other(erro.msg))?;
    let master = nucleo::usuarios::criar(login, nome, 4, senha, &[], None)
        .and_then(|master| nucleo::usuarios::definir_codigo(master.id, codigo));
    if let Err(erro) = master {
        nucleo::chaves::desfazer_criacao();
        return Err(io::Error::other(erro.msg).into());
    }
    nucleo::banco::trancar();
    Ok(senha_mestra)
}

/// Desfaz um banco que acabou de ser criado (a configuração não pôde ser gravada).
pub(super) fn desfazer(raiz: &Path) {
    nucleo::caminhos::definir_raiz(raiz);
    nucleo::chaves::desfazer_criacao();
}

#[derive(Deserialize)]
#[serde(tag = "acao", rename_all = "snake_case")]
enum Pedido {
    Criar { raiz: PathBuf, nome: String, login: String, senha: String, codigo: String },
    Conferir { pasta: PathBuf },
    Desfazer { raiz: PathBuf },
}

/// `baiacu-servidor --database`: um pedido em JSON pela entrada padrão, a resposta em JSON na
/// saída (`{"ok": ...}` ou `{"erro": "..."}`).
pub(super) fn executar_processo() -> Resultado<()> {
    let mut texto = String::new();
    io::stdin().take(64 * 1024).read_to_string(&mut texto)?;
    let resposta = match serde_json::from_str::<Pedido>(&texto) {
        Err(_) => json!({"erro": "Pedido desconhecido."}),
        Ok(Pedido::Criar { raiz, nome, login, senha, codigo }) => {
            match criar_banco(&raiz, &nome, &login, &senha, &codigo) {
                Ok(senha_mestra) => json!({"ok": {"senha_mestra": senha_mestra}}),
                Err(erro) => json!({"erro": erro.to_string()}),
            }
        }
        Ok(Pedido::Conferir { pasta }) => match raiz_de_database_existente(&pasta) {
            Ok(raiz) => json!({"ok": {"raiz": raiz}}),
            Err(erro) => json!({"erro": erro.to_string()}),
        },
        Ok(Pedido::Desfazer { raiz }) => {
            desfazer(&raiz);
            json!({"ok": null})
        }
    };
    println!("{resposta}");
    Ok(())
}

/// Roda um pedido em `baiacu-servidor --database` e devolve o `ok` da resposta.
pub(super) fn em_processo(pedido: &Value) -> Resultado<Value> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe()?;
    let mut filho = Command::new(exe)
        .arg("--database")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut entrada) = filho.stdin.take() {
        entrada.write_all(pedido.to_string().as_bytes())?;
    }
    let saida = filho.wait_with_output()?;
    let resposta: Value = serde_json::from_slice(&saida.stdout)
        .map_err(|_| io::Error::other("O processo do database não respondeu."))?;
    match resposta.get("ok") {
        Some(valor) => Ok(valor.clone()),
        None => Err(io::Error::other(
            resposta["erro"].as_str().unwrap_or("Não foi possível concluir.").to_owned(),
        )
        .into()),
    }
}
