import 'dart:async';
import 'dart:io';
import 'dart:ui' show AppExitResponse;

import 'package:flutter/material.dart';
import 'package:flutter/foundation.dart' show kDebugMode;
import 'package:flutter/services.dart' show MethodChannel;
import 'package:flutter_localizations/flutter_localizations.dart';

import 'acesso/acesso.dart';
import 'acesso/perfil_servidor.dart';
import 'app/app.dart';
import 'app/casca.dart';
import 'diagnostico.dart';
import 'escala.dart';
import 'kit/flet.dart';
import 'editor_layout.dart';
import 'tema.dart';
import 'servidor/app_painel.dart';

void main(List<String> args) {
  LigacaoComEscala.iniciar();
  // Na instalação do servidor, o executável da pasta "painel" só abre o painel.
  final painelInstalado = File(
    '${File(Platform.resolvedExecutable).parent.path}${Platform.pathSeparator}painel-servidor.marker',
  ).existsSync();
  if (painelInstalado ||
      (args.length == 1 && args.single == '--baiacu-painel-servidor')) {
    abrirAppPainel(
      raiz: (kDebugMode ? Platform.environment['NFSE_RAIZ'] : null) ??
          (painelInstalado
              ? File(Platform.resolvedExecutable).parent.parent.path
              : File(Platform.resolvedExecutable).parent.path),
    );
    return;
  }
  if (args.length == 1 && args.single == '--baiacu-validar-inicializacao') {
    final dados = Directory.systemTemp.createTempSync('baiacu-partida-');
    Never terminar(int codigo) {
      try {
        dados.deleteSync(recursive: true);
      } on FileSystemException {
        exit(1);
      }
      exit(codigo);
    }

    FlutterError.onError = (erro) {
      FlutterError.presentError(erro);
      terminar(1);
    };
    WidgetsBinding.instance.platformDispatcher.onError = (erro, pilha) {
      stderr.writeln('$erro\n$pilha');
      terminar(1);
    };
    Nucleo.iniciar(dados.path);
    runApp(
      RepaintBoundary(
        child: EmissorApp(
          aoPrepararAcesso: () async {
            await WidgetsBinding.instance.waitUntilFirstFrameRasterized;
            // Código reservado ao teste de partida. Uma saída normal não confirma a versão.
            terminar(42);
          },
        ),
      ),
    );
    return;
  }
  final cliente = args.length == 1 && args.single == '--baiacu-cliente';
  // Tudo o que aparece na tela e cada ação vão para o log (trilha.dart). No modo cliente, o
  // log é o do servidor: as linhas levam o nome deste computador.
  Trilha.instalar(
    (linhas) => Nucleo.chamar<Object?>('registro.registrar', {
      'nome': 'tela',
      'linhas': linhas,
    }),
  );
  Trilha.computador = cliente ? Platform.localHostname : '';
  var nucleoIniciado = false;
  void iniciarLocal() {
    if (nucleoIniciado) return;
    Nucleo.iniciar(raizDoBaiacu());
    nucleoIniciado = true;
    // A trilha da tela (já na tela de acesso) só grava no nível de log que a inclui.
    unawaited(lerNivelDoLog());
    Nucleo.chamar<Object?>('registro.registrar', {
      'nome': 'app',
      'msg': 'Aplicativo iniciado.',
    });
  }

  Nucleo.modoCliente = cliente;
  if (!cliente) iniciarLocal();
  // Erros não tratados da tela vão para o log em disco (antes, só para o console).
  void registrarErro(String origem, Object erro, StackTrace? pilha) {
    try {
      Nucleo.chamar<Object?>('registro.registrar', {
        'nome': 'app',
        'nivel': 'error',
        'msg':
            'Erro não tratado ($origem): $erro${pilha == null ? '' : '\n$pilha'}',
      }).catchError((_) => null);
    } catch (_) {}
  }

  final tratadorPadrao = FlutterError.onError;
  FlutterError.onError = (detalhes) {
    registrarErro('tela', detalhes.exception, detalhes.stack);
    tratadorPadrao?.call(detalhes);
  };
  WidgetsBinding.instance.platformDispatcher.onError = (erro, pilha) {
    registrarErro('assíncrono', erro, pilha);
    return true;
  };
  runApp(
    RepaintBoundary(
      child: EmissorApp(
        modoClienteInicial: cliente,
        iniciarLocal: iniciarLocal,
      ),
    ),
  );
}

class EmissorApp extends StatefulWidget {
  const EmissorApp({
    super.key,
    this.aoPrepararAcesso,
    this.modoClienteInicial = false,
    this.iniciarLocal,
  });

  final VoidCallback? aoPrepararAcesso;
  final bool modoClienteInicial;
  final VoidCallback? iniciarLocal;

  @override
  State<EmissorApp> createState() => _EmissorAppState();
}

class _EmissorAppState extends State<EmissorApp> with WidgetsBindingObserver {
  static const _janela = MethodChannel('baiacu/janela');
  final _navegador = GlobalKey<NavigatorState>();
  App? _app;
  bool _avaliandoSaida = false;
  late bool _modoCliente = widget.modoClienteInicial;
  String? _versao;

  Future<void> _lerVersao() async {
    try {
      final versao = await _janela.invokeMethod<String>('versao');
      if (mounted) setState(() => _versao = versao);
    } catch (erro) {
      debugPrint('Versão do executável indisponível: $erro');
    }
  }

  Future<bool> _alternarModo(bool cliente) async {
    try {
      if (await _janela.invokeMethod<bool>('alternarModo', cliente) == false) {
        return false;
      }
      Nucleo.modoCliente = cliente;
      Trilha.computador = cliente ? Platform.localHostname : '';
      if (!cliente) {
        Diagnostico.ativarNormal();
        widget.iniciarLocal?.call();
      }
      _modoCliente = cliente;
      // Na próxima vez, o Baiacu abre no modo escolhido agora.
      unawaited(PerfilServidor.salvarUltimaEscolha(cliente: cliente));
      return true;
    } catch (erro) {
      debugPrint('Não foi possível mudar de modo: $erro');
      return false;
    }
  }

  @override
  void reassemble() {
    super.reassemble();
    revisaoDoEstilo++;
    limparTemasParaHotReload();
  }

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _lerVersao();
    _janela.setMethodCallHandler((chamada) async {
      if (chamada.method == 'fecharParaInstalar') {
        if (_avaliandoSaida || _saidaBloqueada()) return;
        _avaliandoSaida = true;
        final app = _app;
        if (app != null && app.viva) app.pararTimers(encerrarRede: false);
        await _arrumarParaFechar();
        await _encerrar();
        return;
      }
      if (chamada.method == 'sairDaBandeja' &&
          await _pedirSaida(daBandeja: true) == AppExitResponse.exit) {
        await _encerrar();
      }
    });
  }

  /// Fecha o processo depois da saída confirmada e arrumada. O núcleo para de responder e o
  /// runner esconde a janela e termina o laço de mensagens; o motor do Flutter é desmontado fora
  /// de qualquer callback. Devolver "exit" ao pedido de saída fazia o Flutter se destruir dentro
  /// da própria resposta (travava alguns segundos e terminava com c000041d).
  Future<void> _encerrar() => encerrarProcesso();

  Future<void> _arrumarParaFechar() async {
    if (_modoCliente) {
      await _app?.sair();
      return;
    }
    await App.arrumarParaFechar().timeout(
      const Duration(seconds: 2),
      onTimeout: () {},
    );
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _janela.setMethodCallHandler(null);
    super.dispose();
  }

  @override
  Future<AppExitResponse> didRequestAppExit() async {
    if (await _pedirSaida() != AppExitResponse.exit) {
      return AppExitResponse.cancel;
    }
    // A resposta ao Flutter é "cancelar": quem fecha é o runner, depois de a resposta voltar.
    Future(_encerrar);
    return AppExitResponse.cancel;
  }

  bool _saidaBloqueada() {
    final app = _app;
    if (app == null || !app.viva || !app.ocupado) return false;
    app.toast(
      'Conclua a operação ou a decisão de transmissão pendente antes de fechar.',
      erro: true,
    );
    return true;
  }

  Future<AppExitResponse> _pedirSaida({bool daBandeja = false}) async {
    if (_avaliandoSaida) return AppExitResponse.cancel;
    _avaliandoSaida = true;
    try {
      if (!daBandeja && _app?.minimizarAoFechar == true) {
        try {
          if (await _janela.invokeMethod<bool>('ocultarNaBandeja') == true) {
            return AppExitResponse.cancel;
          }
        } catch (e) {
          debugPrint('Falha ao mover o Baiacu para a bandeja: $e');
        }
      }
      final contexto = _navegador.currentContext;
      if (contexto == null || _saidaBloqueada()) return AppExitResponse.cancel;
      final confirmou = await showDialog<bool>(
        context: contexto,
        barrierDismissible: false,
        // kit: exceção — a saída também acontece na tela de acesso, antes de existir o App
        // (e o Dialogo do kit precisa dele); a janela usa o AlertDialog do tema.
        builder: (context) => AlertDialog(
          title: const Tx('Sair do Baiacu NFS-e?', idLayout: 'Texto.main.sairDoBaiacuNfsE'),
          content: const SizedBox(
            width: 440,
            child: Tx('Deseja realmente sair do programa?', idLayout: 'Texto.main.desejaRealmenteSairDoPrograma'),
          ),
          actions: [
            Botao.texto(
              'Cancelar',
              focoInicial: true,
              aoClicar: () => Navigator.pop(context, false),
              idLayout: 'Sair.botaoCancelar',
            ),
            Botao(
              'Sair',
              aoClicar: () => Navigator.pop(context, true),
              idLayout: 'Sair.botaoSair',
            ),
          ],
        ),
      );
      if (confirmou != true || _saidaBloqueada()) return AppExitResponse.cancel;

      final app = _app;
      if (app != null && app.viva) app.pararTimers(encerrarRede: false);
      await _arrumarParaFechar();
      return AppExitResponse.exit;
    } finally {
      _avaliandoSaida = false;
    }
  }

  void _entrou(Usuario u) {
    if (widget.iniciarLocal != null) {
      unawaited(PerfilServidor.salvarUltimaEscolha(cliente: false));
    }
    final app = App(
      u,
      aoSair: _saiu,
      aoMudarAparencia: () {
        if (mounted) setState(() {});
      },
    );
    setState(() => _app = app);
  }

  Future<void> _entrouCliente(
    Usuario usuario,
    Future<void> Function() sairDoServidor,
  ) async {
    widget.iniciarLocal?.call();
    final app = await App.conectar(
      usuario,
      aoSair: _saiu,
      aoMudarAparencia: () {
        if (mounted) setState(() {});
      },
      sairDoServidor: sairDoServidor,
    );
    if (mounted) {
      setState(() => _app = app);
    } else {
      app.encerrar();
    }
  }

  void _perdeuSessaoCliente() {
    _app?.encerrar();
    _saiu();
  }

  void _saiu() {
    Trilha.tela = 'Acesso';
    // As telas de acesso usam sempre as cores PADRÃO.
    aparenciaAtual = Aparencia.padrao;
    if (mounted) setState(() => _app = null);
  }

  @override
  Widget build(BuildContext context) {
    // As telas de acesso usam sempre as cores PADRÃO: as personalizadas moram no banco, que na
    // partida ainda está trancado — depois de um "Sair" a cara tem de ser a mesma.
    final app = _app;
    final cores = app == null ? Aparencia.padrao : aparenciaAtual;
    return MaterialApp(
      navigatorKey: _navegador,
      title: 'Baiacu NFS-e',
      debugShowCheckedModeBanner: false,
      theme: temaApp(cores: cores),
      themeMode: ThemeMode.light,
      // pt-BR: traduz o menu de contexto dos campos de texto (Recortar/Copiar/Colar/Selecionar tudo).
      locale: const Locale('pt', 'BR'),
      supportedLocales: const [Locale('pt', 'BR'), Locale('en', 'US')],
      localizationsDelegates: const [
        GlobalMaterialLocalizations.delegate,
        GlobalWidgetsLocalizations.delegate,
        GlobalCupertinoLocalizations.delegate,
      ],
      // Janela pequena: a tela inteira encolhe por igual (ver escala.dart).
      builder: (context, child) => EditorLayout(
        raiz:
            (kDebugMode ? Platform.environment['NFSE_RAIZ'] : null) ??
            File(Platform.resolvedExecutable).parent.path,
        child: NaEscala(child: child!),
      ),
      home: Scaffold(
        backgroundColor: corHex(cores.fundo),
        body: Stack(
          fit: StackFit.expand,
          children: [
            if (_modoCliente || app == null)
              Offstage(
                offstage: app != null,
                child: ExcludeFocus(
                  excluding: app != null,
                  child: TelaAcesso(
                    aoEntrar: _entrou,
                    aoEntrarCliente: _entrouCliente,
                    aoPerderSessaoCliente: _perdeuSessaoCliente,
                    aoPreparar: widget.aoPrepararAcesso,
                    modoClienteInicial: _modoCliente,
                    alternarModo: widget.iniciarLocal == null
                        ? null
                        : _alternarModo,
                    versao: _versao,
                  ),
                ),
              ),
            if (app != null) Casca(key: ObjectKey(app), app: app),
          ],
        ),
      ),
    );
  }
}
