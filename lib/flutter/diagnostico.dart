import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart' show kDebugMode, kIsWeb;

final _pastaPrograma = File(Platform.resolvedExecutable).parent.path;
final _instalado = File('$_pastaPrograma/installed.marker').existsSync();

/// Instalação compartilhada (instalador, dados em ProgramData) ou versão portátil.
bool get baiacuInstalado => _instalado;

/// A instalação usa ProgramData e o ZIP usa a pasta do executável.
String raizDoBaiacu() {
  if (_instalado) {
    final dados = Platform.environment['ProgramData'];
    if (dados == null || dados.isEmpty) {
      throw StateError(
        'Não foi possível localizar ProgramData. Repare a instalação do Baiacu.',
      );
    }
    return '$dados/Baiacu NFS-e';
  }
  if (kDebugMode) {
    final dev = Platform.environment['NFSE_RAIZ'];
    if (dev != null && dev.isNotEmpty) return dev;
  }
  return _pastaPrograma;
}

/// Registra metadados de operação. Argumentos, respostas e textos da tela ficam fora.
///
/// Grava no nível debug do log (Configurações › Geral › Logs): no normal, não grava. As
/// variáveis de ambiente forçam, para o suporte: `BAIACU_CLIENTE_DEBUG` (ou, no painel,
/// `BAIACU_SERVER_DEBUG`) =1 liga e =0 desliga, qualquer que seja o nível.
abstract final class Diagnostico {
  static bool? _forcadoPor(String variavel) =>
      switch (kIsWeb ? null : Platform.environment[variavel]) {
        '1' => true,
        '0' => false,
        _ => null,
      };

  /// Ligado ou desligado pela variável de ambiente (nulo = segue o nível do log).
  static bool? _forcado =
      _forcadoPor('BAIACU_CLIENTE_DEBUG') ??
      (const bool.fromEnvironment('BAIACU_SERVER_DEBUG') ? true : null);

  /// O nível do log em vigor pede o diagnóstico (debug ou debug + trilha).
  static bool _nivelDebug = false;

  static bool ativo = _forcado ?? false;
  static void Function(String)? _enviarLinha;

  /// Quem mais precisa saber da mudança (a conexão com o servidor roda noutro isolate).
  static void Function(bool)? aoMudar;

  static void _recalcular() {
    final novo = _forcado ?? _nivelDebug;
    if (novo == ativo) return;
    ativo = novo;
    aoMudar?.call(novo);
  }

  /// O nível do log mudou (ou foi lido): "normal", "debug" ou "debug_trilha".
  static void seguirNivel(String nivel) {
    _nivelDebug = nivel == 'debug' || nivel == 'debug_trilha';
    _recalcular();
  }

  static void ativarCliente() {
    _processo = 'cliente';
    _forcado = _forcadoPor('BAIACU_CLIENTE_DEBUG');
    _recalcular();
  }

  static void ativarNormal() {
    _processo = 'baiacu';
    _forcado = _forcadoPor('BAIACU_CLIENTE_DEBUG');
    _recalcular();
  }

  /// O painel do servidor grava em `ProgramData\Baiacu NFS-e Server\logs\painel`, com ou
  /// sem o Baiacu instalado neste computador.
  static void ativarServidor() {
    _processo = 'servidor-painel';
    _forcado = _forcadoPor('BAIACU_SERVER_DEBUG');
    _recalcular();
    if (kIsWeb) return;
    final dados = Platform.environment['ProgramData'];
    if (dados != null && dados.isNotEmpty) {
      final sep = Platform.pathSeparator;
      _pastaServidor = Directory(
        '$dados${sep}Baiacu NFS-e Server${sep}logs${sep}painel',
      );
    }
  }

  static String _processo = 'baiacu';
  static Directory? _pastaServidor;

  static Directory get pastaLogs =>
      _pastaServidor ??
      Directory('${raizDoBaiacu()}${Platform.pathSeparator}logs');

  static void encaminhar(void Function(String) enviar, bool ativado) {
    _enviarLinha = enviar;
    ativo = ativado;
  }

  static const _limite = 4 * 1024 * 1024;
  static final _inicio = DateTime.now().millisecondsSinceEpoch;
  static Future<void> _fila = Future<void>.value();
  static int _aguardando = 0;
  static final _tamanhos = <String, int>{};
  static final _origemAcao = Object();

  static String campo(String valor) => valor
      .replaceAll(RegExp(r'[^a-zA-Z0-9._-]'), '_')
      .replaceAll(RegExp(r'[a-fA-F0-9]{8,}|[0-9]{4,}'), '_')
      .charactersSeguros;

  static void registrar(
    String categoria,
    String operacao,
    String fase, {
    int? pedido,
    int? conexao,
    int? tempoUs,
    String? resultado,
  }) {
    if (!ativo || _aguardando >= 256) return;
    final agora = DateTime.now().toUtc().toIso8601String();
    final controle = Zone.current[_origemAcao] as String?;
    final linha =
        '$agora DEBUG ${campo(categoria)} operacao=${campo(operacao)} '
        'fase=${campo(fase)}${pedido == null ? '' : ' pedido=$pedido'}'
        '${conexao == null ? '' : ' conexao=$conexao'}'
        '${controle == null ? '' : ' controle=$controle'}'
        '${tempoUs == null ? '' : ' duracao_us=$tempoUs'}'
        '${resultado == null ? '' : ' resultado=${campo(resultado)}'}\n';
    final enviar = _enviarLinha;
    if (enviar != null) {
      enviar(linha);
    } else if (!kIsWeb) {
      receberLinha(linha);
    }
  }

  static void receberLinha(String linha) {
    if (_aguardando >= 256) return;
    final processo = _processo;
    _aguardando++;
    _fila = _fila
        .then((_) => _gravar(processo, linha))
        .whenComplete(() => _aguardando--);
    unawaited(_fila);
  }

  static void acionar(String? id, void Function()? acao) {
    if (!ativo) {
      acao?.call();
      return;
    }
    final tempo = Stopwatch()..start();
    final controle = id ?? 'sem_id';
    registrar('interface', controle, 'acionado');
    try {
      runZoned(() => acao?.call(), zoneValues: {_origemAcao: campo(controle)});
      registrar(
        'interface',
        controle,
        'despachado',
        tempoUs: tempo.elapsedMicroseconds,
      );
    } catch (erro) {
      registrar(
        'interface',
        controle,
        'erro',
        tempoUs: tempo.elapsedMicroseconds,
        resultado: erro.runtimeType.toString(),
      );
      rethrow;
    }
  }

  static Future<void> _gravar(String processo, String linha) async {
    try {
      final sep = Platform.pathSeparator;
      final pasta = _instalado && _pastaServidor == null
          ? '${pastaLogs.path}${sep}diagnostico'
          : pastaLogs.path;
      final arquivo = File('$pasta$sep$processo-debug-$pid-$_inicio.log');
      var tamanho = _tamanhos[processo];
      if (tamanho == null) {
        await arquivo.parent.create(recursive: true);
        await arquivo.create(exclusive: true);
        _tamanhos[processo] = tamanho = 0;
      }
      if (tamanho + linha.length > _limite) {
        await arquivo.writeAsString(linha);
        _tamanhos[processo] = linha.length;
      } else {
        await arquivo.writeAsString(linha, mode: FileMode.append);
        _tamanhos[processo] = tamanho + linha.length;
      }
    } on FileSystemException {
      // A operação do usuário continua quando não há onde gravar o diagnóstico.
    }
  }
}

extension on String {
  String get charactersSeguros => length > 100 ? substring(0, 100) : this;
}
