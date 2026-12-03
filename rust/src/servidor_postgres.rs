//! Persistência PostgreSQL do servidor Baiacu.
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use openssl::{
    memcmp,
    ssl::{SslConnector, SslMethod},
};
use postgres::{Client, Config, GenericClient, Row, config::SslMode, error::SqlState};
use postgres_openssl::MakeTlsConnector;
use r2d2_postgres::{
    PostgresConnectionManager,
    r2d2::{Pool, PooledConnection},
};
use serde_json::{Value, json};

use crate::{
    banco,
    cadastro::{self, TomadorForm},
    despacho,
    erro::{Erro, Res},
    permissoes, texto,
    usuarios::{self, Usuario},
};

type Gerenciador = PostgresConnectionManager<MakeTlsConnector>;
pub(crate) const CONEXOES: u32 = 12;

// Todos os comandos usam a mesma autorização e a fotografia de uma única instrução.
macro_rules! com_acesso {
    ($sql:literal) => {
        concat!(
            "WITH acesso AS (SELECT 1 FROM baiacu_servidor.usuario u
             JOIN baiacu_servidor.prestador p ON p.documento=$3
             WHERE u.id=$1 AND u.login=$2 AND u.ativo AND
               (u.nivel=4 OR (u.nivel >= $4 AND EXISTS (
                 SELECT 1 FROM baiacu_servidor.escopo e
                 WHERE e.usuario=u.id AND e.prestador=p.documento)))) ",
            $sql
        )
    };
}

#[path = "servidor_emissao.rs"]
mod emissao;
pub use emissao::preparar_emissao_piloto;

pub struct BancoPostgres {
    pool: Option<Pool<Gerenciador>>,
    identidade: String,
    niveis: BTreeMap<String, i64>,
    emissao_piloto: bool,
}

impl Drop for BancoPostgres {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn_blocking(move || drop(pool));
            } else {
                drop(pool);
            }
        }
    }
}

fn configuracao(url: &str) -> Res<(Config, MakeTlsConnector)> {
    let mut config: Config = url
        .parse()
        .map_err(|_| Erro::valor("Conexão PostgreSQL inválida."))?;
    config
        .connect_timeout(Duration::from_secs(3))
        .application_name("baiacu-servidor")
        .options("-c statement_timeout=5000 -c lock_timeout=1500");
    if config.get_ssl_mode() != SslMode::Disable {
        config.ssl_mode(SslMode::Require);
    }
    let mut tls = SslConnector::builder(SslMethod::tls_client())
        .map_err(|_| Erro::runtime("Não foi possível iniciar TLS para PostgreSQL."))?;
    if let Some(ca) = std::env::var_os("BAIACU_POSTGRES_CA") {
        tls.set_ca_file(ca)
            .map_err(|_| Erro::valor("A autoridade certificadora para PostgreSQL é inválida."))?;
    }
    Ok((config, MakeTlsConnector::new(tls.build())))
}

fn erro_pg(erro: postgres::Error) -> Erro {
    match erro.code() {
        Some(c)
            if c == &SqlState::LOCK_NOT_AVAILABLE
                || c == &SqlState::QUERY_CANCELED
                || c == &SqlState::T_R_SERIALIZATION_FAILURE
                || c == &SqlState::T_R_DEADLOCK_DETECTED =>
        {
            Erro::novo(
                "ServidorOcupado",
                "O banco está ocupado. Aguarde e tente novamente.",
            )
        }
        _ => {
            if let Some(codigo) = erro.code() {
                super::servidor::debug(format_args!(
                    "banco=postgres fase=erro sqlstate={}",
                    codigo.code()
                ));
            }
            Erro::runtime("Não foi possível concluir a operação no PostgreSQL.")
        }
    }
}

fn usuario(row: &Row) -> Usuario {
    Usuario {
        id: row.get(0),
        login: row.get(1),
        nome: row.get(2),
        nivel: row.get(3),
        ativo: row.get(4),
    }
}

impl BancoPostgres {
    fn nivel_tomador(&self, escrita: Option<&str>) -> Res<i64> {
        let leitura = permissoes::efetivo("clientes.consultar", &self.niveis)?;
        match escrita {
            Some(regra) => Ok(leitura.max(permissoes::efetivo(regra, &self.niveis)?)),
            None => Ok(leitura),
        }
    }

    /// Deve rodar em thread bloqueante quando chamado a partir de Tokio.
    pub fn abrir(url: &str) -> Res<Self> {
        let (config, tls) = configuracao(url)?;
        let pool = Pool::builder()
            .max_size(CONEXOES)
            .min_idle(Some(4))
            .test_on_check_out(false)
            .connection_timeout(Duration::from_millis(750))
            .build(PostgresConnectionManager::new(config, tls))
            .map_err(|_| Erro::runtime("Não foi possível conectar ao PostgreSQL."))?;
        let base = pool
            .get()
            .map_err(|_| Erro::runtime("PostgreSQL indisponível."))?
            .query_opt(
                "SELECT identidade, permissoes,
                        to_regclass('baiacu_servidor.pedido_emissao') IS NOT NULL
                 FROM baiacu_servidor.base WHERE unica",
                &[],
            )
            .map_err(erro_pg)?
            .ok_or_else(|| {
                Erro::valor("Importe uma base Baiacu para o PostgreSQL antes de iniciar.")
            })?;
        let niveis = permissoes::interpretar_niveis(base.get(1))?;
        Ok(Self {
            pool: Some(pool),
            identidade: base.get(0),
            niveis,
            emissao_piloto: base.get(2),
        })
    }

    pub(crate) fn identidade(&self) -> &str {
        &self.identidade
    }

    fn con(&self) -> Res<PooledConnection<Gerenciador>> {
        self.pool
            .as_ref()
            .ok_or_else(|| Erro::runtime("PostgreSQL indisponível."))?
            .get()
            .map_err(|_| Erro::novo("ServidorOcupado", "O banco está ocupado."))
    }

    pub(crate) fn entrar(&self, login: &str, senha: &str) -> Res<Usuario> {
        let login = usuarios::normalizar_login(login);
        let linha = self.con()?.query_opt(
            "SELECT id, login, nome, nivel, ativo, sal, hash FROM baiacu_servidor.usuario WHERE login=$1",
            &[&login],
        ).map_err(erro_pg)?;
        if let Some(linha) = linha {
            let sal: &[u8] = linha.get(5);
            let hash: &[u8] = linha.get(6);
            let u = usuario(&linha);
            if u.ativo
                && !senha.is_empty()
                && hash.len() == 32
                && memcmp::eq(&usuarios::hash(senha, sal), hash)
            {
                return Ok(u);
            }
        }
        Err(Erro::valor("Credenciais inválidas."))
    }

    pub(crate) fn operador(&self, anterior: &Usuario) -> Res<Usuario> {
        self.con()?.query_opt(
            "SELECT id, login, nome, nivel, ativo FROM baiacu_servidor.usuario WHERE id=$1 AND login=$2 AND ativo",
            &[&anterior.id, &anterior.login],
        ).map_err(erro_pg)?.as_ref().map(usuario)
            .ok_or_else(|| Erro::trancado("Entre novamente no servidor."))
    }

    fn autorizar_em(
        &self,
        con: &mut impl GenericClient,
        prestador: &str,
        escrita: Option<&str>,
    ) -> Res<()> {
        let anterior = permissoes::operador_da_sessao()?;
        let linha = con
            .query_opt(
                "SELECT u.nivel, e.usuario IS NOT NULL
             FROM baiacu_servidor.usuario u CROSS JOIN baiacu_servidor.prestador p
             LEFT JOIN baiacu_servidor.escopo e ON e.usuario=u.id AND e.prestador=p.documento
             WHERE u.id=$1 AND u.login=$2 AND u.ativo AND p.documento=$3",
                &[&anterior.id, &anterior.login, &prestador],
            )
            .map_err(erro_pg)?;
        let (nivel, vinculado): (i64, bool) = linha
            .map(|r| (r.get(0), r.get(1)))
            .ok_or_else(|| Erro::valor("Este prestador não está liberado para o seu usuário."))?;
        if nivel >= usuarios::NIVEL_MASTER {
            return Ok(());
        }
        if !vinculado {
            return Err(Erro::valor(
                "Este prestador não está liberado para o seu usuário.",
            ));
        }
        permissoes::verificar_niveis_tomador(nivel, &self.niveis, escrita)
    }

    pub(crate) fn pode_consultar(&self, prestador: &str) -> Res<()> {
        self.autorizar_em(&mut *self.con()?, prestador, None)
    }

    pub(crate) fn pode_alterar(&self, prestador: &str, regra: &str) -> Res<()> {
        self.autorizar_em(&mut *self.con()?, prestador, Some(regra))
    }

    pub(crate) fn prestadores(&self) -> Res<Value> {
        let anterior = permissoes::operador_da_sessao()?;
        let rows = self
            .con()?
            .query(
                "SELECT p.dados FROM baiacu_servidor.prestador p
             JOIN baiacu_servidor.usuario u ON u.id=$1 AND u.login=$2 AND u.ativo
             LEFT JOIN baiacu_servidor.escopo e ON e.usuario=u.id AND e.prestador=p.documento
             WHERE u.nivel=4 OR e.usuario IS NOT NULL ORDER BY p.documento",
                &[&anterior.id, &anterior.login],
            )
            .map_err(erro_pg)?;
        despacho::js(
            rows.into_iter()
                .map(|r| r.get::<_, Value>(0))
                .collect::<Vec<_>>(),
        )
    }

    pub(crate) fn listar(&self, prestador: &str) -> Res<Value> {
        self.listar_dados(prestador, None)
    }

    pub(crate) fn pagina(&self, prestador: &str, depois: &str, limite: i64) -> Res<Value> {
        self.listar_dados(prestador, Some((depois, limite)))
    }

    fn listar_dados(&self, prestador: &str, pagina: Option<(&str, i64)>) -> Res<Value> {
        use postgres::types::Type;
        let inicio = Instant::now();
        let operador = permissoes::operador_da_sessao()?;
        let nivel = self.nivel_tomador(None)?;
        let (depois, limite) = pagina.unwrap_or(("", i64::MAX - 1));
        let mut con = self.con()?;
        let pool_us = inicio.elapsed().as_micros();
        let sql = Instant::now();
        let rows = con
            .query_typed(
                com_acesso!(
                    "SELECT t.documento, t.nome FROM acesso
                 LEFT JOIN LATERAL (SELECT documento, nome FROM baiacu_servidor.tomador
                   WHERE prestador=$3 AND documento>$5 ORDER BY documento LIMIT $6) t ON true
                 ORDER BY t.documento"
                ),
                &[
                    (&operador.id, Type::INT8),
                    (&operador.login, Type::TEXT),
                    (&prestador, Type::TEXT),
                    (&nivel, Type::INT8),
                    (&depois, Type::TEXT),
                    (&(limite + 1), Type::INT8),
                ],
            )
            .map_err(erro_pg)?;
        let sql_us = sql.elapsed().as_micros();
        drop(con);
        if rows.is_empty() {
            return Err(sem_acesso());
        }
        let mut lista: Vec<_> = rows
            .into_iter()
            .filter_map(|r| {
                r.get::<_, Option<String>>(0)
                    .map(|d| (d, r.get::<_, String>(1)))
            })
            .collect();
        super::servidor::debug(format_args!(
            "banco=postgres fase=leitura pool_us={pool_us} sql_us={sql_us} linhas={}",
            lista.len()
        ));
        if let Some((_, limite)) = pagina {
            let limite = limite as usize;
            let mais = lista.len() > limite;
            lista.truncate(limite);
            let proxima = mais.then(|| lista[limite - 1].0.clone());
            return Ok(json!({"linhas": lista.into_iter().map(|(documento,nome)| {
                json!({"documento":documento, "xNome":nome})
            }).collect::<Vec<_>>(), "proxima":proxima}));
        }
        lista.sort_by_cached_key(|(doc, nome)| {
            let chave = texto::sort_nome(nome);
            (
                if chave.is_empty() {
                    "~".to_owned()
                } else {
                    chave
                },
                doc.clone(),
            )
        });
        Ok(Value::Array(
            lista
                .into_iter()
                .map(|(documento, nome)| {
                    let nome_exibido = if nome.is_empty() { "Sem nome" } else { &nome };
                    json!({"documento": documento, "xNome": nome,
                "display":format!("{nome_exibido} — {}", texto::format_documento(&documento))})
                })
                .collect(),
        ))
    }

    pub(crate) fn obter(&self, prestador: &str, documento: &str) -> Res<Value> {
        use postgres::types::Type;
        let operador = permissoes::operador_da_sessao()?;
        let nivel = self.nivel_tomador(None)?;
        let doc = texto::only_doc(documento);
        let linha = self
            .con()?
            .query_typed_opt(
                com_acesso!(
                    "SELECT t.dados,t.revisao FROM acesso LEFT JOIN baiacu_servidor.tomador t
             ON t.prestador=$3 AND t.documento=$5"
                ),
                &[
                    (&operador.id, Type::INT8),
                    (&operador.login, Type::TEXT),
                    (&prestador, Type::TEXT),
                    (&nivel, Type::INT8),
                    (&doc, Type::TEXT),
                ],
            )
            .map_err(erro_pg)?
            .ok_or_else(sem_acesso)?;
        let form = linha
            .get::<_, Option<Value>>(0)
            .ok_or_else(|| Erro::nao_encontrado("Cadastro indisponível."))?;
        Ok(json!({"form":form, "revisao":linha.get::<_, String>(1)}))
    }

    fn mutar(
        &self,
        prestador: &str,
        regra: &str,
        sql: &str,
        valores: &[(&(dyn postgres::types::ToSql + Sync), postgres::types::Type)],
    ) -> Res<()> {
        let inicio = Instant::now();
        let mut con = self.con()?;
        let pool_us = inicio.elapsed().as_micros();
        let inicio = Instant::now();
        let mut tx = con.transaction().map_err(erro_pg)?;
        use postgres::types::Type;
        let operador = permissoes::operador_da_sessao()?;
        let nivel = self.nivel_tomador(Some(regra))?;
        let mut args: Vec<(&(dyn postgres::types::ToSql + Sync), Type)> = vec![
            (&operador.id, Type::INT8),
            (&operador.login, Type::TEXT),
            (&prestador, Type::TEXT),
            (&nivel, Type::INT8),
        ];
        args.extend_from_slice(valores);
        let resultado = tx.query_typed_one(sql, &args).map_err(erro_pg)?;
        if !resultado.get::<_, bool>(0) {
            return Err(sem_acesso());
        }
        if !resultado.get::<_, bool>(1) {
            return Err(Erro::novo(
                "ConflitoDeRevisao",
                "Este cadastro mudou desde que você o abriu.",
            ));
        }
        let transacao_us = inicio.elapsed().as_micros();
        let commit = Instant::now();
        // Não converte erro no COMMIT em uma resposta que convide a repetir a escrita.
        tx.commit().map_err(|_| {
            Erro::novo(
                "GravacaoIncerta",
                "Confira a versão gravada antes de repetir a operação.",
            )
        })?;
        super::servidor::debug(format_args!(
            "banco=postgres conexao={} fase=gravacao pool_us={pool_us} transacao_us={transacao_us} commit_us={}",
            crate::contexto_cliente::atual(),
            commit.elapsed().as_micros()
        ));
        Ok(())
    }

    pub(crate) fn salvar(
        &self,
        prestador: &str,
        form: &TomadorForm,
        esperada: Option<&str>,
    ) -> Res<String> {
        let erros = form.validate();
        if !erros.is_empty() {
            return Err(Erro::valor(format!(
                "Cadastro inválido: {}",
                erros.join(". ")
            )));
        }
        let ini = cadastro::ini_de_secoes(&form.to_sections())?;
        let documento = texto::only_doc(&form.documento);
        let nome = texto::upper_text(&form.xNome);
        let dados = serde_json::to_value(TomadorForm::from_config(&ini))?;
        let revisao = hex::encode(crate::chaves::aleatorio(16));
        use postgres::types::Type;
        if let Some(esperada) = esperada {
            self.mutar(
                prestador,
                "clientes.editar",
                com_acesso!(
                    ", alterado AS (UPDATE baiacu_servidor.tomador SET nome=$6,dados=$7,revisao=$8
                 WHERE prestador=$3 AND documento=$5 AND revisao=$9 AND EXISTS(SELECT 1 FROM acesso)
                 RETURNING 1) SELECT EXISTS(SELECT 1 FROM acesso), EXISTS(SELECT 1 FROM alterado)"
                ),
                &[
                    (&documento, Type::TEXT),
                    (&nome, Type::TEXT),
                    (&dados, Type::JSONB),
                    (&revisao, Type::TEXT),
                    (&esperada, Type::TEXT),
                ],
            )?;
        } else {
            self.mutar(prestador, "clientes.adicionar",
                com_acesso!(", alterado AS (INSERT INTO baiacu_servidor.tomador (prestador,documento,nome,dados,revisao)
                 SELECT $3,$5,$6,$7,$8 FROM acesso ON CONFLICT (prestador,documento) DO NOTHING
                 RETURNING 1) SELECT EXISTS(SELECT 1 FROM acesso), EXISTS(SELECT 1 FROM alterado)"),
                &[(&documento,Type::TEXT),(&nome,Type::TEXT),(&dados,Type::JSONB),(&revisao,Type::TEXT)])?;
        }
        Ok(revisao)
    }

    pub(crate) fn excluir(&self, prestador: &str, documento: &str, revisao: &str) -> Res<()> {
        let documento = texto::only_doc(documento);
        use postgres::types::Type;
        self.mutar(
            prestador,
            "clientes.excluir",
            com_acesso!(
                ", alterado AS (DELETE FROM baiacu_servidor.tomador
             WHERE prestador=$3 AND documento=$5 AND revisao=$6 AND EXISTS(SELECT 1 FROM acesso)
             RETURNING 1) SELECT EXISTS(SELECT 1 FROM acesso), EXISTS(SELECT 1 FROM alterado)"
            ),
            &[(&documento, Type::TEXT), (&revisao, Type::TEXT)],
        )
    }
}

fn sem_acesso() -> Erro {
    Erro::novo(
        "PermissaoNegada",
        "Este prestador não está liberado para o seu usuário.",
    )
}

/// Importa apenas o recorte compartilhado. Usar uma cópia SQLCipher offline já destrancada.
pub fn importar_piloto(url: &str) -> Res<()> {
    let (config, tls) = configuracao(url)?;
    let mut destino: Client = config.connect(tls).map_err(erro_pg)?;
    let origem = banco::conn()?;
    let mut destino = destino.transaction().map_err(erro_pg)?;
    destino
        .batch_execute("SELECT pg_advisory_xact_lock(715264102)")
        .and_then(|_| destino.batch_execute(include_str!("../recursos/servidor_postgres.sql")))
        .map_err(erro_pg)?;
    let identidade = hex::encode(crate::chaves::aleatorio(32));
    let niveis = banco::get_meta_em(&origem, permissoes::META)?;
    permissoes::interpretar_niveis(&niveis)?;
    let inseridos = destino
        .execute(
            "INSERT INTO baiacu_servidor.base VALUES (true,$1,$2) ON CONFLICT DO NOTHING",
            &[&identidade, &niveis],
        )
        .map_err(erro_pg)?;
    if inseridos != 1 {
        return Err(Erro::valor(
            "O PostgreSQL já tem uma base Baiacu importada.",
        ));
    }
    for u in usuarios::listar()? {
        let (sal, hash): (Vec<u8>, Vec<u8>) = origem.query_row(
            "SELECT senha_salt, senha_hash FROM usuarios WHERE id=?1",
            [u.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        destino
            .execute(
                "INSERT INTO baiacu_servidor.usuario VALUES ($1,$2,$3,$4,$5,$6,$7)",
                &[&u.id, &u.login, &u.nome, &u.nivel, &u.ativo, &sal, &hash],
            )
            .map_err(erro_pg)?;
    }
    for p in cadastro::list_prestadores()? {
        let dados = serde_json::to_value(&p)?;
        destino
            .execute(
                "INSERT INTO baiacu_servidor.prestador VALUES ($1,$2)",
                &[&p.documento, &dados],
            )
            .map_err(erro_pg)?;
        let mut stmt =
            origem.prepare("SELECT usuario_id FROM usuario_prestadores WHERE prestador=?1")?;
        for user in stmt.query_map([&p.documento], |r| r.get::<_, i64>(0))? {
            destino
                .execute(
                    "INSERT INTO baiacu_servidor.escopo VALUES ($1,$2)",
                    &[&user?, &p.documento],
                )
                .map_err(erro_pg)?;
        }
        for t in cadastro::list_tomadores(&p.documento)? {
            let dados =
                serde_json::to_value(cadastro::get_tomador_form(&p.documento, &t.documento)?)?;
            let revisao = hex::encode(crate::chaves::aleatorio(16));
            destino
                .execute(
                    "INSERT INTO baiacu_servidor.tomador VALUES ($1,$2,$3,$4,$5)",
                    &[&p.documento, &t.documento, &t.xNome, &dados, &revisao],
                )
                .map_err(erro_pg)?;
        }
    }
    destino.commit().map_err(erro_pg)
}
