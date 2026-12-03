//! Regras que o administrador define no painel do Baiacu NFS-e Server e valem para todos os
//! computadores clientes: ambiente, série e número travados e a sincronização do Cofre.
//!
//! Ficam num arquivo da pasta de dados do servidor (`regras.json`), e não no banco: o painel
//! precisa ler e mudar as regras mesmo antes de alguém entrar, quando a chave do banco ainda não
//! foi liberada.
use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::{PoisonError, RwLock},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cofre;
use crate::erro::{Erro, Res};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Regras {
    /// Ambiente, série e número ficam os gravados no servidor: nenhum computador muda.
    pub ambiente_fixo: bool,
    /// O servidor sincroniza o Cofre sozinho, de tempos em tempos.
    pub cofre_automatico: bool,
    /// "atual" = o ambiente gravado no prestador; "ambos" = produção e homologação.
    pub cofre_ambientes: String,
    /// Minutos entre as rodadas automáticas (um de `cofre::INTERVALOS`).
    pub cofre_intervalo: i64,
    /// Os computadores podem pedir a sincronização do prestador em uso.
    pub sincronizacao_manual: bool,
}

impl Default for Regras {
    fn default() -> Self {
        Self {
            ambiente_fixo: false,
            cofre_automatico: false,
            cofre_ambientes: "atual".into(),
            cofre_intervalo: 60,
            sincronizacao_manual: true,
        }
    }
}

impl Regras {
    fn conferir(&self) -> Res<()> {
        if !matches!(self.cofre_ambientes.as_str(), "atual" | "ambos") {
            return Err(Erro::valor("Ambientes da sincronização inválidos."));
        }
        if !cofre::INTERVALOS.contains(&self.cofre_intervalo) {
            return Err(Erro::valor("Intervalo da sincronização inválido."));
        }
        Ok(())
    }

    /// A configuração do Cofre que vale no servidor: todos os prestadores com certificado.
    pub(crate) fn config_do_cofre(&self) -> cofre::Config {
        cofre::Config {
            ambientes: self.cofre_ambientes.clone(),
            automatica: self.cofre_automatico,
            prestadores: "todos".into(),
            intervalo: self.cofre_intervalo,
        }
    }

    /// Para o painel e para os computadores clientes.
    pub fn json(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        v["opcoes_intervalo"] = json!(cofre::INTERVALOS);
        v
    }
}

struct Estado {
    arquivo: Option<PathBuf>,
    regras: Regras,
}

static ESTADO: RwLock<Estado> = RwLock::new(Estado {
    arquivo: None,
    regras: Regras {
        ambiente_fixo: false,
        cofre_automatico: false,
        cofre_ambientes: String::new(),
        cofre_intervalo: 60,
        sincronizacao_manual: true,
    },
});

/// Lê as regras do arquivo (ou o padrão, se ele não existe ou não é válido).
pub fn carregar(arquivo: PathBuf) {
    let regras = fs::read(&arquivo)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Regras>(&bytes).ok())
        .filter(|r| r.conferir().is_ok())
        .unwrap_or_default();
    let mut estado = ESTADO.write().unwrap_or_else(PoisonError::into_inner);
    estado.arquivo = Some(arquivo);
    estado.regras = regras;
}

/// As regras em vigor.
pub fn atuais() -> Regras {
    let estado = ESTADO.read().unwrap_or_else(PoisonError::into_inner);
    if estado.arquivo.is_none() {
        return Regras::default();
    }
    estado.regras.clone()
}

/// Confere, grava (arquivo ao lado + troca de nome) e passa a valer na hora. Os campos que não
/// vierem continuam como estão: o painel de terminal manda só o que mudou, e uma regra não pode
/// voltar ao padrão porque outra foi alterada.
pub fn definir(novas: &Value) -> Res<Regras> {
    let invalidas = || Erro::valor("Regras do servidor inválidas.");
    let mudancas = novas.as_object().ok_or_else(invalidas)?;
    let mut estado = ESTADO.write().unwrap_or_else(PoisonError::into_inner);
    let arquivo = estado
        .arquivo
        .clone()
        .ok_or_else(|| Erro::runtime("As regras do servidor ainda não foram carregadas."))?;
    let mut combinadas = serde_json::to_value(&estado.regras).map_err(|_| invalidas())?;
    let campos = combinadas.as_object_mut().ok_or_else(invalidas)?;
    for (chave, valor) in mudancas {
        campos.insert(chave.clone(), valor.clone());
    }
    let regras: Regras = serde_json::from_value(combinadas).map_err(|_| invalidas())?;
    regras.conferir()?;
    let provisorio = arquivo.with_extension("json.tmp");
    let gravar = || -> Res<()> {
        let mut saida = fs::File::create(&provisorio)?;
        saida.write_all(&serde_json::to_vec_pretty(&regras)?)?;
        saida.sync_all()?;
        drop(saida);
        fs::rename(&provisorio, &arquivo)?;
        Ok(())
    };
    if let Err(e) = gravar() {
        let _ = fs::remove_file(&provisorio);
        return Err(e);
    }
    estado.regras = regras.clone();
    Ok(regras)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn grava_confere_e_recarrega() {
        let pasta = std::env::temp_dir().join(format!("baiacu-regras-{}", std::process::id()));
        fs::create_dir_all(&pasta).unwrap();
        let arquivo = pasta.join("regras.json");
        carregar(arquivo.clone());
        assert_eq!(atuais(), Regras::default());
        assert!(definir(&json!({"cofre_intervalo": 7})).is_err());
        assert!(definir(&json!({"cofre_ambientes": "todos"})).is_err());
        let novas = definir(&json!({"ambiente_fixo": true, "cofre_automatico": true, "cofre_intervalo": 30})).unwrap();
        assert!(novas.ambiente_fixo && novas.cofre_automatico && novas.sincronizacao_manual);
        carregar(arquivo.clone());
        assert_eq!(atuais().cofre_intervalo, 30);
        let cfg = atuais().config_do_cofre();
        assert_eq!((cfg.prestadores.as_str(), cfg.intervalo), ("todos", 30));
        // Só o que mudou (como manda o painel de terminal): as outras regras continuam.
        let parcial = definir(&json!({"sincronizacao_manual": false})).unwrap();
        assert!(parcial.ambiente_fixo && parcial.cofre_automatico && !parcial.sincronizacao_manual);
        assert_eq!(parcial.cofre_intervalo, 30);
        assert!(definir(&json!({"ambiente_fixo": "sim"})).is_err());
        assert!(definir(&json!(["ambiente_fixo"])).is_err());
        carregar(arquivo.clone());
        assert_eq!(atuais(), parcial);
        let _ = fs::remove_dir_all(&pasta);
    }
}
