import 'dart:async';
import 'dart:js_interop';

import 'package:web/web.dart' as web;

import 'transporte_painel.dart';
import 'vigia_desenho_web.dart';

String codigoInstalacao = '';

/// A página foi recarregada sozinha porque o navegador parou de desenhar a tela.
bool painelRecarregadoPeloVigia() => VigiaDoDesenho.foiRecarregado();

void prepararNavegador() {
  final uri = Uri.base;
  final fragmento = uri.fragment;
  if (fragmento.startsWith('instalacao=')) {
    codigoInstalacao = Uri.splitQueryString(fragmento)['instalacao'] ?? '';
    web.window.history.replaceState(null, '', uri.path);
  } else if (uri.queryParameters['instalacao'] case final codigo?) {
    codigoInstalacao = codigo;
    web.window.history.replaceState(null, '', uri.path);
  }
}

Future<TransportePainel> abrirTransporte(IniciarProcesso? iniciar) async {
  final origem = Uri.base;
  final uri = Uri(
    scheme: 'wss',
    host: origem.host,
    port: origem.port,
    path: '/ws',
  );
  final socket = web.WebSocket(uri.toString());
  final abriu = Completer<void>();
  final linhas = StreamController<String>();
  var fechado = false;
  final erro = const FalhaTransportePainel(
    'Não foi possível conectar ao servidor. Confira o endereço e o certificado HTTPS.',
  );
  socket.addEventListener('open', ((web.Event _) => abriu.complete()).toJS);
  socket.addEventListener(
    'message',
    ((web.Event evento) {
      final dados = (evento as web.MessageEvent).data.dartify();
      if (dados is String && !linhas.isClosed) {
        linhas.add(dados);
      }
    }).toJS,
  );
  socket.addEventListener(
    'close',
    ((web.Event _) {
      fechado = true;
      if (!abriu.isCompleted) abriu.completeError(erro);
      unawaited(linhas.close());
    }).toJS,
  );
  try {
    await abriu.future.timeout(const Duration(seconds: 12));
  } on TimeoutException {
    socket.close();
    throw erro;
  }
  return (
    linhas: linhas.stream,
    enviar: (String linha) {
      if (fechado) throw erro;
      try {
        socket.send(linha.toJS);
      } on Object {
        throw erro;
      }
    },
    fechar: () => socket.close(),
  );
}

Future<String?> escolherPasta({String? pastaInicial}) =>
    throw UnsupportedError('Informe o caminho da pasta no servidor.');

Future<String?> salvarArquivo({
  required String titulo,
  String nome = '',
  List<String> extensoes = const [],
}) => throw UnsupportedError('O navegador escolhe a pasta do download.');

Future<ArquivoPainel?> escolherBackup() {
  final entrada = web.HTMLInputElement()
    ..type = 'file'
    ..accept = '.zip,application/zip';
  final resultado = Completer<ArquivoPainel?>();
  entrada.addEventListener(
    'change',
    ((web.Event _) {
      final arquivo = entrada.files?.item(0);
      resultado.complete(
        arquivo == null ? null : (nome: arquivo.name, arquivo: arquivo),
      );
    }).toJS,
  );
  entrada.addEventListener(
    'cancel',
    ((web.Event _) {
      if (!resultado.isCompleted) resultado.complete(null);
    }).toJS,
  );
  entrada.click();
  return resultado.future;
}

Future<void> enviarBackup(String url, ArquivoPainel arquivo) async {
  try {
    final resposta = await web.window
        .fetch(
          url.toJS,
          web.RequestInit(method: 'POST', body: arquivo.arquivo as web.File),
        )
        .toDart;
    if (resposta.ok) return;
  } on Object {
    throw const FalhaTransportePainel(
      'A conexão caiu durante o envio do backup.',
    );
  }
  throw const FalhaTransportePainel('O servidor recusou o envio do backup.');
}

void baixarArquivo(String url) {
  final link = web.HTMLAnchorElement()
    ..href = url
    ..download = '';
  link.click();
}
