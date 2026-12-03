import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'dart:math';

import 'package:crypto/crypto.dart';

import '../canal_nucleo.dart';
import '../diagnostico.dart';
import 'credenciais_wts.dart';
import 'perfil_servidor.dart';

/// Código gerado pelo Baiacu NFS-e Server. Ele leva a chave e a impressão digital do
/// certificado; o endereço do servidor vem da rota de cada computador (rede local, VPN,
/// internet).
class CodigoAcesso {
  const CodigoAcesso._(this.chave, this.certificado);

  static const prefixo = 'BAIACU1.';
  static final _chave = RegExp(r'^[A-Za-z0-9_-]{43}$');
  static final _certificado = RegExp(r'^[a-f0-9]{64}$');

  final String chave;
  final String certificado;

  factory CodigoAcesso.ler(String texto) {
    if (texto.startsWith(prefixo) && texto.length <= 1024) {
      try {
        final corpo = utf8.decode(
          base64Url.decode(
            base64Url.normalize(texto.substring(prefixo.length)),
          ),
        );
        if (jsonDecode(corpo)
            case {
              'chave': final String chave,
              'certificado': final String certificado,
            }
            when _chave.hasMatch(chave) && _certificado.hasMatch(certificado)) {
          return CodigoAcesso._(chave, certificado);
        }
      } on FormatException {
        // Mostra a mesma mensagem para qualquer código malformado.
      }
    }
    throw ErroNucleo(
      'CodigoAcessoInvalido',
      'Cole o código de acesso gerado pelo Baiacu NFS-e Server.',
    );
  }
}

String? _versao;

/// Versão do pacote instalado (release-version.txt, ao lado do executável). Vazia em
/// desenvolvimento.
Future<String> _versaoDoPrograma() async {
  if (_versao case final String versao) return versao;
  try {
    final arquivo = File(
      '${File(Platform.resolvedExecutable).parent.path}${Platform.pathSeparator}release-version.txt',
    );
    _versao = _textoDeCabecalho(await arquivo.readAsString());
  } on FileSystemException {
    _versao = '';
  }
  return _versao!;
}

/// Cabeçalhos HTTP aceitam só texto ASCII visível.
String _textoDeCabecalho(String texto) {
  final limpo = texto
      .replaceAll(RegExp(r'[^\x20-\x7E]'), '')
      .replaceAll('"', '')
      .trim();
  return limpo.length > 120 ? limpo.substring(0, 120) : limpo;
}

Uri destinoRemoto(String texto) {
  const portaPadrao = 8443;
  final destino = texto.trim();
  final ip = InternetAddress.tryParse(destino);
  if (ip?.type == InternetAddressType.IPv6) {
    return Uri(scheme: 'https', host: ip!.address, port: portaPadrao);
  }
  final comEsquema = destino.contains('://');
  final uri = destinoHttps(comEsquema ? destino : 'https://$destino');
  // No esquema HTTPS, o Uri omite uma porta 443 escrita explicitamente.
  final portaInformada =
      comEsquema || Uri.tryParse('baiacu://$destino')?.hasPort == true;
  return portaInformada ? uri : uri.replace(port: portaPadrao);
}

Uri destinoHttps(String endereco) {
  final uri = Uri.tryParse(endereco);
  if (uri == null ||
      (uri.scheme != 'https' && uri.scheme != 'wss') ||
      uri.host.isEmpty ||
      uri.port < 1 ||
      uri.port > 65535 ||
      uri.userInfo.isNotEmpty ||
      uri.hasQuery ||
      uri.hasFragment ||
      (uri.path.isNotEmpty && uri.path != '/')) {
    throw ErroNucleo(
      'EnderecoInvalido',
      'Informe um endereço HTTPS do servidor.',
    );
  }
  return uri;
}

String destinoWts(String texto) {
  final destino = texto.trim();
  final partes = RegExp(
    r'^(?:[a-zA-Z0-9.-]+|\[[a-fA-F0-9:.]+\])(?::([0-9]{1,5}))?$',
  ).firstMatch(destino);
  final portaTexto = partes?.group(1);
  final porta = portaTexto == null ? null : int.parse(portaTexto);
  final uri = Uri.tryParse('rdp://$destino');
  if (partes == null ||
      uri == null ||
      uri.host.isEmpty ||
      (porta != null && (porta < 1 || porta > 65535))) {
    throw ErroNucleo(
      'EnderecoWtsInvalido',
      'Informe o nome ou IP do servidor WTS.',
    );
  }
  return destino;
}

Future<void> testarConexaoWts(String destino) async {
  final endereco = destinoWts(destino);
  final uri = Uri.parse('rdp://$endereco');
  try {
    final teste = await Socket.connect(
      uri.host,
      uri.hasPort ? uri.port : 3389,
      timeout: const Duration(seconds: 4),
    );
    teste.destroy();
  } on SocketException {
    throw ErroNucleo(
      'WtsIndisponivel',
      'O servidor de Área de Trabalho Remota não respondeu.',
    );
  }
}

Future<void> abrirConexaoWts(
  String destino,
  String usuario,
  String senha,
) async {
  if (!Platform.isWindows) {
    throw ErroNucleo(
      'WtsIndisponivel',
      'Abra a Área de Trabalho Remota pelo Windows.',
    );
  }
  final windows = Platform.environment['SystemRoot'];
  if (windows == null) {
    throw ErroNucleo(
      'WtsIndisponivel',
      'Área de Trabalho Remota indisponível.',
    );
  }
  final endereco = destinoWts(destino);
  if (RegExp(r'[\x00-\x1f]').hasMatch(usuario) ||
      (usuario.isEmpty && senha.isNotEmpty)) {
    throw ErroNucleo(
      'UsuarioWtsInvalido',
      'Informe o usuário do Windows para conectar pelo WTS.',
    );
  }
  await testarConexaoWts(endereco);
  final exe = '$windows\\System32\\mstsc.exe';
  if (usuario.isEmpty) {
    await Process.start(exe, ['/v:$endereco'], mode: ProcessStartMode.detached);
    return;
  }
  final configuracao = await Isolate.run(
    () => configuracaoWts(endereco, usuario, senha),
  );
  final pasta = await Directory.systemTemp.createTemp('baiacu-wts-');
  try {
    final arquivo = File('${pasta.path}\\conexao.rdp');
    await arquivo.writeAsBytes(configuracao, flush: true);
    final processo = await Process.start(exe, [arquivo.path]);
    unawaited(processo.stdout.drain<void>());
    unawaited(processo.stderr.drain<void>());
    unawaited(
      processo.exitCode.whenComplete(() => _limparConfiguracaoWts(pasta)),
    );
  } catch (_) {
    await _limparConfiguracaoWts(pasta);
    rethrow;
  }
}

Future<void> _limparConfiguracaoWts(Directory pasta) async {
  try {
    await pasta.delete(recursive: true);
  } on FileSystemException {
    // O arquivo temporário contém apenas a senha protegida pelo Windows.
  }
}

abstract interface class ConexaoServidor {
  Stream<Map<String, dynamic>> get eventos;
  Future<void> get fim;
  Future<T> chamar<T>(String metodo, [Map<String, Object?> args = const {}]);
  void fechar();
}

class CanalServidor implements ConexaoServidor {
  CanalServidor._(this._socket) {
    _socket.pingInterval = const Duration(seconds: 5);
    _socket.listen(
      _receber,
      onError: (Object erro) => _encerrar(erro.runtimeType.toString()),
      onDone: () => _encerrar('socket_encerrado'),
    );
  }

  final WebSocket _socket;
  final _respostas = CanalNucleo();
  final _pendentes = <int, (String, Stopwatch)>{};
  final _eventos = StreamController<Map<String, dynamic>>.broadcast();
  final _fim = Completer<void>();
  int _id = 0;
  int? _conexao;

  @override
  Stream<Map<String, dynamic>> get eventos => _eventos.stream;
  @override
  Future<void> get fim => _fim.future;

  static String gerarIdentificador() {
    final fonte = Random.secure();
    return List.generate(
      16,
      (_) => fonte.nextInt(256).toRadixString(16).padLeft(2, '0'),
    ).join();
  }

  static Future<CanalServidor> conectar(
    String endereco,
    String codigo,
    String identificador,
  ) async {
    final convite = codigo.startsWith(CodigoAcesso.prefixo)
        ? CodigoAcesso.ler(codigo)
        : null;
    if (endereco.isEmpty) {
      throw ErroNucleo(
        'EnderecoInvalido',
        'Informe o endereço do servidor na rota de conexão.',
      );
    }
    final uri = destinoHttps(endereco);
    final ca = Platform.environment['BAIACU_CLIENTE_CA_PEM'];
    SecurityContext? seguranca;
    if (convite != null) {
      seguranca = SecurityContext(withTrustedRoots: false);
    } else if (ca != null && ca.isNotEmpty) {
      try {
        seguranca = SecurityContext(withTrustedRoots: true)
          ..setTrustedCertificatesBytes(await File(ca).readAsBytes());
      } on Exception {
        throw ErroNucleo(
          'CertificadoInvalido',
          'Não foi possível carregar a autoridade certificadora do cliente.',
        );
      }
    }
    final http = HttpClient(context: seguranca)
      ..connectionTimeout = const Duration(seconds: 4);
    if (convite != null) {
      http.findProxy = (_) => 'DIRECT';
      http.badCertificateCallback = (cert, host, port) {
        final agora = DateTime.now();
        return host == uri.host &&
            port == uri.port &&
            !agora.isBefore(cert.startValidity) &&
            agora.isBefore(cert.endValidity) &&
            sha256.convert(cert.der).toString() == convite.certificado;
      };
    }
    try {
      final socket =
          await WebSocket.connect(
            uri.replace(scheme: 'wss', path: '/v1/baiacu').toString(),
            customClient: http,
            headers: {
              HttpHeaders.authorizationHeader:
                  'Bearer ${convite?.chave ?? codigo}',
              'x-baiacu-cliente': identificador,
              'x-baiacu-dispositivo': await PerfilServidor.dispositivo,
              'x-baiacu-nome-pc': Platform.localHostname.replaceAll(
                RegExp(r'[^a-zA-Z0-9._-]'),
                '_',
              ),
              // Para a lista de dispositivos do painel do servidor.
              'x-baiacu-versao': await _versaoDoPrograma(),
              'x-baiacu-sistema': _textoDeCabecalho(
                Platform.operatingSystemVersion,
              ),
            },
          ).timeout(
            const Duration(seconds: 6),
            onTimeout: () {
              http.close(force: true);
              throw TimeoutException('O servidor não respondeu.');
            },
          );
      return CanalServidor._(socket);
    } on WebSocketException catch (erro) {
      if (erro.httpStatusCode == 401) {
        throw ErroNucleo(
          'CodigoConexaoInvalido',
          'O servidor recusou o código de conexão.',
        );
      }
      if (erro.httpStatusCode == 428) {
        throw ErroNucleo(
          'ComputadorPendente',
          'Este computador aguarda aprovação no painel do servidor.',
        );
      }
      if (erro.httpStatusCode == 403) {
        throw ErroNucleo(
          'ComputadorBloqueado',
          'Este computador está impedido de acessar o servidor.',
        );
      }
      rethrow;
    } finally {
      http.close();
    }
  }

  @override
  Future<T> chamar<T>(String metodo, [Map<String, Object?> args = const {}]) =>
      chamarAcompanhando<T>(metodo, args);

  Future<T> chamarAcompanhando<T>(
    String metodo,
    Map<String, Object?> args, {
    void Function(Object?)? aoAvisar,
  }) async {
    if (_fim.isCompleted) throw _desconectado();
    final id = ++_id;
    final pedido = jsonEncode({'id': id, 'metodo': metodo, 'args': args});
    final resposta = _respostas.preparar<T>(id, aoAvisar: aoAvisar);
    _pendentes[id] = (metodo, Stopwatch()..start());
    Diagnostico.registrar(
      'servidor',
      metodo,
      'envio',
      pedido: id,
      conexao: _conexao,
    );
    try {
      _socket.add(pedido);
    } catch (erro, pilha) {
      _registrarFim(id, 'falha_envio');
      _respostas.falhar(id, erro, pilha);
    }
    // O servidor pode ter gravado mesmo quando a resposta se perdeu.
    return resposta.timeout(
      Duration(seconds: metodo == 'aplicativo' ? 180 : 15),
      onTimeout: () {
        _registrarFim(id, 'tempo_excedido');
        _respostas.falhar(id, _desconectado(), StackTrace.current);
        _encerrar('tempo_excedido');
        throw _desconectado();
      },
    );
  }

  void _receber(dynamic mensagem) {
    try {
      final quadro = jsonDecode(mensagem as String) as Map<String, dynamic>;
      if (quadro['id'] case final int id) {
        final resposta = quadro['resposta'] as Map<String, dynamic>;
        if (quadro['conexao'] case final int conexao) {
          _conexao = conexao;
        }
        if (resposta.containsKey('aviso')) {
          _respostas.responder(id, resposta);
          return;
        }
        final erro = resposta['erro'];
        _registrarFim(
          id,
          erro is Map ? erro['tipo'] as String? ?? 'erro' : 'ok',
        );
        _respostas.responder(id, resposta);
      } else if (quadro['evento'] is String && !_fim.isCompleted) {
        _eventos.add(quadro);
      }
    } catch (_) {
      _encerrar('protocolo_invalido');
    }
  }

  ErroNucleo _desconectado() => ErroNucleo(
    'ServidorDesconectado',
    'A conexão caiu. Confira os dados do servidor antes de repetir uma gravação.',
  );

  void _registrarFim(int id, String resultado) {
    final pedido = _pendentes.remove(id);
    if (pedido == null) return;
    Diagnostico.registrar(
      'servidor',
      pedido.$1,
      'resposta',
      pedido: id,
      conexao: _conexao,
      tempoUs: pedido.$2.elapsedMicroseconds,
      resultado: resultado,
    );
  }

  void _encerrar(String motivo) {
    if (_fim.isCompleted) return;
    _fim.complete();
    Diagnostico.registrar(
      'servidor',
      'conexao',
      'encerrada',
      conexao: _conexao,
      resultado: motivo,
    );
    for (final id in _pendentes.keys.toList(growable: false)) {
      _registrarFim(id, motivo);
      _respostas.falhar(id, _desconectado(), StackTrace.current);
    }
    _pendentes.clear();
    unawaited(_eventos.close());
    unawaited(_socket.close());
  }

  @override
  void fechar() => _encerrar('encerrada_pelo_cliente');
}
