CREATE TABLE IF NOT EXISTS baiacu_servidor.contador_dps (
    prestador text REFERENCES baiacu_servidor.prestador(documento),
    ambiente smallint CHECK (ambiente = 2),
    serie integer CHECK (serie BETWEEN 0 AND 89999),
    ultimo_numero bigint NOT NULL CHECK (ultimo_numero BETWEEN 0 AND 999999999999999),
    PRIMARY KEY (prestador, ambiente, serie)
);

CREATE TABLE IF NOT EXISTS baiacu_servidor.pedido_emissao (
    prestador text NOT NULL,
    operador bigint REFERENCES baiacu_servidor.usuario(id),
    pedido text CHECK (pedido ~ '^[0-9a-f]{32}$'),
    ambiente smallint NOT NULL,
    serie integer NOT NULL,
    numero bigint NOT NULL CHECK (numero BETWEEN 1 AND 999999999999999),
    tomador text NOT NULL,
    servico text NOT NULL,
    situacao text NOT NULL DEFAULT 'registrado' CHECK (situacao = 'registrado'),
    criado_em timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (prestador, operador, pedido),
    UNIQUE (prestador, ambiente, serie, numero),
    FOREIGN KEY (prestador, ambiente, serie)
        REFERENCES baiacu_servidor.contador_dps(prestador, ambiente, serie)
);
