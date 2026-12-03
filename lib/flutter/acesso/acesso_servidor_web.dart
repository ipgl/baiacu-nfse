import 'package:flutter/material.dart';

import 'acesso.dart' show Usuario;

/// Entrada do modo Cliente, usada somente pelo aplicativo Windows.
class AcessoServidor extends StatelessWidget {
  const AcessoServidor({
    super.key,
    required VoidCallback aoVoltar,
    Future<bool> Function()? podeVoltar,
    String? versao,
    bool salvarPerfil = false,
    Future<void> Function(Usuario, Future<void> Function())? aoEntrar,
    VoidCallback? aoPerderSessao,
  });

  @override
  Widget build(BuildContext context) =>
      throw UnsupportedError('Use o Baiacu para Windows no modo Cliente.');
}
