//! Registro durável do pedido de emissão avulsa em homologação.
use postgres::{GenericClient, Row, types::Type};
use serde_json::{Value, json};

use super::{BancoPostgres, configuracao, erro_pg, sem_acesso};
use crate::{
    cadastro, despacho,
    erro::{Erro, Res},
    permissoes, texto,
};

const HOMOLOGACAO: i16 = 2;
const MAX_DPS: i64 = 999_999_999_999_999;
const TRAVA_MIGRACAO: i64 = 715264103;

fn serie_normalizada(texto: &str) -> Res<i32> {
    if !cadastro::serie_valida(texto) {
        return Err(Erro::valor("Informe uma série de DPS válida."));
    }
    texto
        .parse()
        .map_err(|_| Erro::valor("Série de DPS inválida."))
}

fn protocolo(args: &Value) -> Res<&str> {
    let id = despacho::texto(args, "pedido")?;
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Erro::valor("Informe um identificador de pedido válido."));
    }
    Ok(id)
}

struct Pedido<'a> {
    id: &'a str,
    serie: i32,
    tomador: String,
    servico: &'a str,
}

impl<'a> Pedido<'a> {
    fn ler(args: &'a Value) -> Res<Self> {
        if despacho::texto(args, "ambiente")? != "2" {
            return Err(Erro::valor(
                "O registro de emissão está disponível apenas em homologação.",
            ));
        }
        let tomador = texto::only_doc(despacho::texto(args, "tomador")?);
        if !matches!(tomador.len(), 11 | 14) {
            return Err(Erro::valor("Informe um tomador válido."));
        }
        let servico = despacho::texto(args, "servico")?;
        let slug_valido = servico.strip_prefix("serv").is_some_and(|numero| {
            (1..=20).contains(&numero.len()) && numero.bytes().all(|b| b.is_ascii_digit())
        });
        if !slug_valido {
            return Err(Erro::valor("Informe um código de serviço válido."));
        }
        Ok(Self {
            id: protocolo(args)?,
            serie: serie_normalizada(despacho::texto(args, "serie")?)?,
            tomador,
            servico,
        })
    }

    fn confirmar(&self, registro: &Registro) -> Res<Value> {
        if (self.serie, self.tomador.as_str(), self.servico)
            != (
                registro.serie,
                registro.tomador.as_str(),
                registro.servico.as_str(),
            )
        {
            return Err(Erro::novo(
                "ConflitoDePedido",
                "Este protocolo já foi usado para outro pedido de emissão.",
            ));
        }
        Ok(registro.resposta(self.id))
    }
}

struct Registro {
    serie: i32,
    numero: i64,
    tomador: String,
    servico: String,
    situacao: String,
}

impl Registro {
    fn da_linha(linha: &Row) -> Option<Self> {
        Some(Self {
            serie: linha.get::<_, Option<i32>>(0)?,
            numero: linha.get(1),
            tomador: linha.get(2),
            servico: linha.get(3),
            situacao: linha.get(4),
        })
    }

    fn resposta(&self, id: &str) -> Value {
        json!({
            "pedido": id,
            "ambiente": "2",
            "serie": format!("{:05}", self.serie),
            "numero_dps": self.numero.to_string(),
            "situacao": self.situacao,
        })
    }
}

impl BancoPostgres {
    pub(crate) fn emissao_piloto(&self) -> bool {
        self.emissao_piloto
    }

    fn consultar_em(
        &self,
        con: &mut impl GenericClient,
        prestador: &str,
        id: &str,
    ) -> Res<Option<Registro>> {
        let operador = permissoes::operador_da_sessao()?;
        let nivel = permissoes::efetivo("emitir.transmitir", &self.niveis)?;
        let linhas = con
            .query_typed(
                com_acesso!(
                    "SELECT p.serie, p.numero, p.tomador, p.servico, p.situacao
                 FROM acesso
                 LEFT JOIN baiacu_servidor.pedido_emissao p
                   ON p.prestador=$3 AND p.operador=$1 AND p.pedido=$5"
                ),
                &[
                    (&operador.id, Type::INT8),
                    (&operador.login, Type::TEXT),
                    (&prestador, Type::TEXT),
                    (&nivel, Type::INT8),
                    (&id, Type::TEXT),
                ],
            )
            .map_err(erro_pg)?;
        let linha = linhas.first().ok_or_else(sem_acesso)?;
        Ok(Registro::da_linha(linha))
    }

    pub(crate) fn consultar_emissao(&self, prestador: &str, args: &Value) -> Res<Value> {
        let id = protocolo(args)?;
        let registro = self
            .consultar_em(&mut *self.con()?, prestador, id)?
            .ok_or_else(|| Erro::nao_encontrado("Pedido de emissão não encontrado."))?;
        Ok(registro.resposta(id))
    }

    pub(crate) fn registrar_emissao(&self, prestador: &str, args: &Value) -> Res<Value> {
        let pedido = Pedido::ler(args)?;
        let mut con = self.con()?;
        if let Some(registro) = self.consultar_em(&mut *con, prestador, pedido.id)? {
            return pedido.confirmar(&registro);
        }

        let operador = permissoes::operador_da_sessao()?;
        let nivel = permissoes::efetivo("emitir.transmitir", &self.niveis)?;
        let mut tx = con.transaction().map_err(erro_pg)?;
        let linha = tx
            .query_typed_one(
                com_acesso!(
                    ", cliente AS (
                    SELECT 1 FROM acesso JOIN baiacu_servidor.tomador t
                      ON t.prestador=$3 AND t.documento=$5
                 ), reserva AS (
                    UPDATE baiacu_servidor.contador_dps
                    SET ultimo_numero=ultimo_numero+1
                    WHERE prestador=$3 AND ambiente=$6 AND serie=$7 AND ultimo_numero<$8
                      AND EXISTS (SELECT 1 FROM cliente)
                    RETURNING ultimo_numero
                 ), novo AS (
                    INSERT INTO baiacu_servidor.pedido_emissao
                        (prestador, operador, pedido, ambiente, serie, numero, tomador, servico)
                    SELECT $3, $1, $9, $6, $7, ultimo_numero, $5, $10 FROM reserva
                    ON CONFLICT (prestador, operador, pedido) DO NOTHING
                    RETURNING serie, numero, tomador, servico, situacao
                 ) SELECT novo.*, EXISTS (SELECT 1 FROM acesso), EXISTS (SELECT 1 FROM cliente)
                   FROM (VALUES (1)) AS base(unica) LEFT JOIN novo ON true"
                ),
                &[
                    (&operador.id, Type::INT8),
                    (&operador.login, Type::TEXT),
                    (&prestador, Type::TEXT),
                    (&nivel, Type::INT8),
                    (&pedido.tomador, Type::TEXT),
                    (&HOMOLOGACAO, Type::INT2),
                    (&pedido.serie, Type::INT4),
                    (&MAX_DPS, Type::INT8),
                    (&pedido.id, Type::TEXT),
                    (&pedido.servico, Type::TEXT),
                ],
            )
            .map_err(erro_pg)?;

        if let Some(registro) = Registro::da_linha(&linha) {
            tx.commit().map_err(|_| Erro::novo(
                "RegistroIncerto",
                "Não foi possível confirmar o registro. Consulte ou repita o mesmo pedido com este protocolo.",
            ))?;
            return Ok(registro.resposta(pedido.id));
        }
        // Um reenvio simultâneo pode ter vencido. Desfaz a reserva antes de ler o protocolo.
        tx.rollback().map_err(erro_pg)?;
        if !linha.get::<_, bool>(5) {
            return Err(sem_acesso());
        }
        if let Some(registro) = self.consultar_em(&mut *con, prestador, pedido.id)? {
            return pedido.confirmar(&registro);
        }
        if !linha.get::<_, bool>(6) {
            return Err(Erro::nao_encontrado("Tomador indisponível para a emissão."));
        }
        Err(Erro::valor(
            "A série não tem numeração disponível para este prestador em homologação.",
        ))
    }
}

/// Prepara a série piloto em uma base já importada e devolve o último número registrado.
pub fn preparar_emissao_piloto(url: &str, prestador: &str, serie: &str, ultimo: i64) -> Res<i64> {
    let prestador = texto::only_doc(prestador);
    let serie = serie_normalizada(serie)?;
    if !(0..=MAX_DPS).contains(&ultimo) {
        return Err(Erro::valor(
            "Informe um último número de DPS entre 0 e 999999999999999.",
        ));
    }
    let (config, tls) = configuracao(url)?;
    let mut con = config.connect(tls).map_err(erro_pg)?;
    let mut tx = con.transaction().map_err(erro_pg)?;
    tx.query_one("SELECT pg_advisory_xact_lock($1)", &[&TRAVA_MIGRACAO])
        .map_err(erro_pg)?;
    if tx
        .query_opt(
            "SELECT 1 FROM baiacu_servidor.prestador WHERE documento=$1",
            &[&prestador],
        )
        .map_err(erro_pg)?
        .is_none()
    {
        return Err(Erro::nao_encontrado(
            "Importe o prestador para o PostgreSQL antes de preparar a emissão.",
        ));
    }
    tx.batch_execute(include_str!("../recursos/servidor_emissao_piloto.sql"))
        .map_err(erro_pg)?;
    tx.execute(
        "INSERT INTO baiacu_servidor.contador_dps (prestador, ambiente, serie, ultimo_numero)
         VALUES ($1,$2,$3,$4) ON CONFLICT (prestador, ambiente, serie) DO NOTHING",
        &[&prestador, &HOMOLOGACAO, &serie, &ultimo],
    )
    .map_err(erro_pg)?;
    let numero = tx
        .query_one(
            "SELECT ultimo_numero FROM baiacu_servidor.contador_dps
         WHERE prestador=$1 AND ambiente=$2 AND serie=$3",
            &[&prestador, &HOMOLOGACAO, &serie],
        )
        .map_err(erro_pg)?
        .get(0);
    tx.commit().map_err(erro_pg)?;
    Ok(numero)
}
