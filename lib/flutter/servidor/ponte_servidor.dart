import 'dart:async';
import 'dart:convert';

import '../diagnostico.dart';
import 'plataforma_painel.dart';

export 'transporte_painel.dart' show IniciarProcesso;

/// Falha devolvida pelo serviço ou pela ponte, já em texto para quem usa o programa.
class ErroPainel implements Exception {
  const ErroPainel(this.mensagem, {this.tipo = ''});
  final String mensagem;

  /// "Login" (o painel precisa de alguém que tenha entrado) ou "Nivel4" (a confirmação de
  /// nível 4 venceu ou não veio); vazio nos outros erros.
  final String tipo;

  @override
  String toString() => mensagem;
}

/// Pedidos numerados compartilhados pela ponte local e pelo WebSocket.
class PonteServidor {
  PonteServidor._(this._transporte, this.aoFechar) {
    _leitura = _transporte.linhas.listen(
      _receber,
      onDone: _encerrar,
      onError: (Object _) {
        _transporte.fechar();
        _encerrar();
      },
    );
  }

  static Future<PonteServidor> abrir(
    IniciarProcesso? iniciar,
    void Function() aoFechar,
  ) async {
    try {
      return PonteServidor._(await abrirTransporte(iniciar), aoFechar);
    } on Exception catch (erro) {
      throw ErroPainel(erro.toString());
    }
  }

  final TransportePainel _transporte;
  late final StreamSubscription<String> _leitura;

  void _encerrar() {
    if (_encerrada) return;
    _encerrada = true;
    for (final pendente in _pendentes.values) {
      pendente.$1.completeError(
        const ErroPainel('A conexão com o serviço foi encerrada.'),
      );
    }
    _pendentes.clear();
    Diagnostico.registrar('servidor', 'ponte', 'encerrada');
    aoFechar();
  }

  final void Function() aoFechar;
  final _pendentes =
      <int, (Completer<Object?>, void Function(Map<String, dynamic>)?)>{};
  int _proximo = 1;
  bool _encerrada = false;

  /// Mensagem da ponte quando o painel abriu sem os direitos de administrador.
  String? semPermissao;
  void Function()? aoMudarPermissao;

  bool get encerrada => _encerrada;

  Future<T?> pedir<T>(
    String acao, [
    Map<String, Object?> dados = const {},
    void Function(Map<String, dynamic>)? progresso,
  ]) {
    if (_encerrada) {
      return Future.error(
        const ErroPainel('A conexão com o serviço foi encerrada.'),
      );
    }
    final id = _proximo++;
    final concluir = Completer<Object?>();
    _pendentes[id] = (concluir, progresso);
    if (acao != 'estado' && acao != 'registrar_tela') {
      Diagnostico.registrar('servidor', acao, 'enviado');
    }
    assert(!dados.containsKey('id') && !dados.containsKey('acao'));
    try {
      _transporte.enviar(jsonEncode({...dados, 'id': id, 'acao': acao}));
    } on Exception {
      _pendentes.remove(id);
      concluir.completeError(
        const ErroPainel('O pedido não pôde ser enviado ao servidor.'),
      );
    }
    return concluir.future.then((valor) => valor as T?);
  }

  void _receber(String linha) {
    final Map<String, dynamic> dados;
    try {
      dados = jsonDecode(linha) as Map<String, dynamic>;
    } on FormatException {
      Diagnostico.registrar('servidor', 'ponte', 'mensagem_invalida');
      return;
    }
    if (dados['tipo'] == 'sem_permissao') {
      semPermissao = dados['mensagem'] as String?;
      aoMudarPermissao?.call();
      return;
    }
    final id = dados['id'];
    final pendente = id is int ? _pendentes[id] : null;
    if (pendente == null) return;
    if (dados['progresso'] case final Map<String, dynamic> progresso) {
      pendente.$2?.call(progresso);
      return;
    }
    _pendentes.remove(id);
    if (dados.containsKey('erro')) {
      pendente.$1.completeError(
        ErroPainel(
          dados['erro'] as String? ?? 'O serviço não concluiu o pedido.',
          tipo: dados['tipo'] as String? ?? '',
        ),
      );
    } else {
      pendente.$1.complete(dados['ok']);
    }
  }

  void fechar() {
    if (_encerrada) return;
    _transporte.fechar();
    _encerrar();
    unawaited(_leitura.cancel());
  }
}
