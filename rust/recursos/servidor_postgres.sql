CREATE SCHEMA IF NOT EXISTS baiacu_servidor;
CREATE TABLE IF NOT EXISTS baiacu_servidor.base (
    unica boolean PRIMARY KEY CHECK (unica),
    identidade text NOT NULL,
    permissoes text NOT NULL
);
CREATE TABLE IF NOT EXISTS baiacu_servidor.usuario (
    id bigint PRIMARY KEY,
    login text NOT NULL UNIQUE,
    nome text NOT NULL,
    nivel bigint NOT NULL CHECK (nivel BETWEEN 1 AND 4),
    ativo boolean NOT NULL,
    sal bytea NOT NULL,
    hash bytea NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS usuario_master_unico
    ON baiacu_servidor.usuario (nivel) WHERE nivel = 4;
CREATE TABLE IF NOT EXISTS baiacu_servidor.prestador (
    documento text PRIMARY KEY,
    dados jsonb NOT NULL
);
CREATE TABLE IF NOT EXISTS baiacu_servidor.escopo (
    usuario bigint REFERENCES baiacu_servidor.usuario(id) ON DELETE CASCADE,
    prestador text REFERENCES baiacu_servidor.prestador(documento) ON DELETE CASCADE,
    PRIMARY KEY (usuario, prestador)
);
CREATE TABLE IF NOT EXISTS baiacu_servidor.tomador (
    prestador text REFERENCES baiacu_servidor.prestador(documento) ON DELETE CASCADE,
    documento text NOT NULL,
    nome text NOT NULL,
    dados jsonb NOT NULL,
    revisao text NOT NULL,
    PRIMARY KEY (prestador, documento)
);
