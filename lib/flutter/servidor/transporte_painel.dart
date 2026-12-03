import 'dart:io';

typedef IniciarProcesso =
    Future<Process> Function(String executavel, List<String> argumentos);

typedef TransportePainel = ({
  Stream<String> linhas,
  void Function(String) enviar,
  void Function() fechar,
});

typedef ArquivoPainel = ({String nome, Object arquivo});

class FalhaTransportePainel implements Exception {
  const FalhaTransportePainel(this.mensagem);
  final String mensagem;

  @override
  String toString() => mensagem;
}
