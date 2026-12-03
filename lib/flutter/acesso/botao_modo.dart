import 'package:flutter/material.dart';

import '../kit/flet.dart';

const corBotaoModoAcesso = Color(0xFF1555A0);

class BotaoModoAcesso extends StatelessWidget {
  const BotaoModoAcesso({
    super.key,
    required this.modoCliente,
    required this.aoAlternar,
    this.desabilitado = false,
  });

  final bool modoCliente;
  final VoidCallback aoAlternar;
  final bool desabilitado;

  @override
  Widget build(BuildContext context) => Positioned(
    top: 12,
    right: 12,
    child: Botao(
      modoCliente ? 'Modo Cliente' : 'Modo Normal',
      idLayout: modoCliente
          ? 'Botao.acesso.modoCliente'
          : 'Botao.acesso_servidor.voltar',
      icone: Icons.swap_horiz,
      fundo: corBotaoModoAcesso,
      cor: Colors.white,
      largura: TamanhosAcesso.alternarModo.largura,
      altura: TamanhosAcesso.alternarModo.altura,
      dica: modoCliente
          ? 'Conectar a um servidor Baiacu.'
          : 'Sair do Modo Cliente e voltar ao acesso local.',
      aoClicar: aoAlternar,
      desabilitado: desabilitado,
    ),
  );
}
