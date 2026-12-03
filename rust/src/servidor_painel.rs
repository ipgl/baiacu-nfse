//! Painel do Baiacu NFS-e Server: quem entra, a confirmação de nível 4 das alterações e as
//! operações que mexem no database (conferir o banco de notas, fazer e restaurar backup e trocar
//! a senha mestra).
//!
//! Entrar no painel pede um usuário ativo do database. Alterar o servidor pede a senha de um
//! usuário de nível 4: a confirmação vale alguns minutos. As operações do database pedem a senha
//! de novo, porque é ela que libera a chave do banco, só durante a operação e num contexto
//! próprio, separado das sessões dos computadores.
use std::{
    path::Path,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::erro::{Erro, Res};
use crate::{backup, banco, chaves, cofre, contexto_cliente, despacho, permissoes, usuarios};

/// Contexto das operações do painel. As conexões dos computadores são numeradas a partir de 1 e
/// a sincronização automática usa `u32::MAX`.
const CONTEXTO_DO_PAINEL: u32 = u32::MAX - 1;

/// Confere o usuário e a senha num contexto próprio e tranca o banco de novo no fim.
fn com_usuario<T>(
    login: &str,
    senha: &str,
    nivel_4: bool,
    fazer: impl FnOnce(&usuarios::Usuario) -> Res<T>,
) -> Res<T> {
    // O login só tem letras. Com outra coisa (a senha digitada no campo do usuário, por
    // exemplo), a normalização apagaria números e símbolos e poderia achar uma conta.
    if !login_digitado_valido(login) {
        return Err(Erro::valor("Usuário ou senha inválidos."));
    }
    contexto_cliente::com_cliente(CONTEXTO_DO_PAINEL, || {
        let resultado = (|| {
            let usuario = usuarios::entrar(login, senha)?
                .ok_or_else(|| Erro::valor("Usuário ou senha inválidos."))?;
            if !usuario.ativo {
                return Err(Erro::novo("PermissaoNegada", "Este usuário está desativado."));
            }
            if nivel_4 && !usuario.is_master() {
                return Err(Erro::novo(
                    "PermissaoNegada",
                    "Esta ação exige um usuário de nível 4.",
                ));
            }
            fazer(&usuario)
        })();
        let _ = permissoes::definir_sessao(None);
        banco::trancar();
        resultado
    })
}

/// O usuário digitado no painel (Windows, navegador ou terminal) tem só letras, acentuadas ou
/// não. Quem grava o login no log confere isto antes: o que não passa pode ser uma senha.
pub fn login_digitado_valido(login: &str) -> bool {
    let login = login.trim();
    !login.is_empty() && login.chars().all(char::is_alphabetic)
}

fn como_nivel_4<T>(login: &str, senha: &str, metodo: &str, fazer: impl FnOnce() -> Res<T>) -> Res<T> {
    com_usuario(login, senha, true, |_| despacho::com_acesso_interno(metodo, fazer))
}

/// Entrada no painel: qualquer usuário ativo do database.
pub fn entrar(login: &str, senha: &str) -> Res<Value> {
    com_usuario(login, senha, false, |usuario| {
        Ok(json!({"login": usuario.login, "nome": usuario.nome, "nivel": usuario.nivel}))
    })
}

/// Quanto tempo vale a confirmação de nível 4 no painel.
pub const VALIDADE_CONFIRMACAO: Duration = Duration::from_secs(5 * 60);

struct Confirmacao {
    token: String,
    login: String,
    ate: Instant,
}

/// Confirmações vivas. Ficam na memória do serviço: reiniciá-lo pede a senha de novo.
static CONFIRMACOES: Mutex<Vec<Confirmacao>> = Mutex::new(Vec::new());

/// Confirma uma alteração com a senha de um usuário de nível 4. Devolve o código que libera as
/// alterações do painel até [`VALIDADE_CONFIRMACAO`].
pub fn autorizar(login: &str, senha: &str) -> Res<Value> {
    let login = com_usuario(login, senha, true, |usuario| Ok(usuario.login.clone()))?;
    let token: String = chaves::aleatorio(32).iter().map(|b| format!("{b:02x}")).collect();
    let agora = Instant::now();
    let mut lista = CONFIRMACOES.lock().unwrap_or_else(PoisonError::into_inner);
    lista.retain(|c| c.ate > agora);
    lista.push(Confirmacao { token: token.clone(), login: login.clone(), ate: agora + VALIDADE_CONFIRMACAO });
    Ok(json!({"autorizacao": token, "validade": VALIDADE_CONFIRMACAO.as_secs(), "login": login}))
}

/// Quem confirmou a alteração, se a confirmação ainda vale.
pub fn conferir_autorizacao(token: &str) -> Res<String> {
    if token.is_empty() {
        return Err(Erro::novo(
            "Nivel4",
            "Esta alteração pede a senha de um usuário de nível 4.",
        ));
    }
    let agora = Instant::now();
    let mut lista = CONFIRMACOES.lock().unwrap_or_else(PoisonError::into_inner);
    lista.retain(|c| c.ate > agora);
    lista
        .iter()
        .find(|c| c.token.len() == token.len() && openssl::memcmp::eq(c.token.as_bytes(), token.as_bytes()))
        .map(|c| c.login.clone())
        .ok_or_else(|| {
            Erro::novo("Nivel4", "A confirmação de nível 4 venceu. Confirme de novo.")
        })
}

/// Redefine a senha (e, se pedidos, o login e o nome) do master com a senha mestra, como na tela
/// de login do Baiacu. É a saída de quem esqueceu a senha de nível 4.
pub fn redefinir_master(
    senha_mestra: &str,
    nova_senha: &str,
    novo_login: &str,
    novo_nome: &str,
) -> Res<Value> {
    contexto_cliente::com_cliente(CONTEXTO_DO_PAINEL, || {
        let resultado = despacho::com_acesso_interno("usuarios.redefinir_senha_master", || {
            if !chaves::destrancar_com_mestra(senha_mestra)? {
                return Err(Erro::valor("Senha mestra incorreta."));
            }
            let _ = permissoes::definir_sessao(None);
            let usuario = usuarios::redefinir_senha_master(nova_senha, novo_login, novo_nome)?;
            Ok(json!({"login": usuario.login, "nome": usuario.nome, "nivel": usuario.nivel}))
        });
        let _ = permissoes::definir_sessao(None);
        banco::trancar();
        resultado
    })
}

/// Sem database aberto não há usuários para confirmar nada: o painel deixa escolher ou criar
/// outro database sem a senha (o administrador do Windows já poderia trocar os arquivos).
pub fn database_disponivel() -> bool {
    banco::estado() == "cifrado"
}

/// Encerra as confirmações (troca de database ou restauração).
pub fn esquecer_confirmacoes() {
    CONFIRMACOES.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Confere o banco de notas e, se ele estiver bom, refaz a cópia de segurança. Se houver
/// problema, recupera da cópia (como o Baiacu faz sozinho).
pub fn conferir_notas(login: &str, senha: &str) -> Res<Value> {
    como_nivel_4(login, senha, "cofre.verificar", || {
        if !cofre::existe() {
            return Ok(json!({"mensagem": "O banco de notas ainda não foi criado: nada para conferir."}));
        }
        let estado = cofre::verificar(None);
        let mensagem = if estado == "ok" {
            cofre::copiar_seguranca(true)?;
            "Banco de notas conferido, sem problemas. A cópia de segurança foi refeita.".to_owned()
        } else if estado.starts_with(cofre::INDISPONIVEL) {
            "O banco de notas está em uso agora. Tente de novo em instantes.".to_owned()
        } else {
            let m = cofre::manutencao()?;
            let aviso = m["aviso"].as_str().unwrap_or_default();
            if aviso.is_empty() {
                "O banco de notas tinha um problema e foi conferido de novo.".to_owned()
            } else {
                aviso.to_owned()
            }
        };
        Ok(json!({"mensagem": mensagem, "situacao": cofre::situacao_protecao()}))
    })
}

/// Grava o backup em `destino` (a pasta de dados do servidor; o painel copia para onde o
/// administrador escolheu).
pub fn fazer_backup(login: &str, senha: &str, partes: &[String], destino: &Path) -> Res<Value> {
    como_nivel_4(login, senha, "backup.fazer", || {
        backup::fazer(&destino.to_string_lossy(), partes)
    })
}

/// Restaura o backup, trocando os bancos por inteiro. Quem chama reinicia o servidor depois.
pub fn restaurar_backup(
    login: &str,
    senha: &str,
    arquivo: &str,
    senha_mestra: &str,
    partes: &[String],
) -> Res<Value> {
    como_nivel_4(login, senha, "backup.restaurar", || {
        let backup = backup::examinar(arquivo, senha_mestra)?;
        let feitos = backup::restaurar(arquivo, partes, senha_mestra)?;
        Ok(json!({"restaurado": feitos, "feito_em": backup["feito_em"]}))
    })
}

/// Troca a senha mestra e devolve a nova (mostrada uma vez). O banco é regravado com uma chave
/// nova: quem chama reinicia o servidor depois.
pub fn trocar_senha_mestra(login: &str, senha: &str) -> Res<String> {
    como_nivel_4(login, senha, "chaves.trocar_senha_mestra", || {
        let nova = chaves::nova_senha_mestra();
        chaves::trocar_senha_mestra(&nova)?;
        Ok(nova)
    })
}
