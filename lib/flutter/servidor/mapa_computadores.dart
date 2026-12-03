import 'dart:math' as math;
import 'dart:ui' show PathMetric, PointMode;

import 'package:flutter/gestures.dart' show GestureBinding, PointerScrollEvent;
import 'package:flutter/material.dart';
import 'package:flutter/scheduler.dart' show Ticker;

import '../kit/flet.dart';

/// Um computador cadastrado no servidor, como o painel recebe do serviço.
class DispositivoServidor {
  const DispositivoServidor({
    required this.id,
    required this.nome,
    required this.ip,
    required this.situacao,
    required this.conexoes,
    this.pingMs,
    this.versao = '',
    this.sistema = '',
    this.primeiroAcesso = 0,
    this.ultimoAcesso = 0,
    this.ultimoOperador = '',
  });

  factory DispositivoServidor.deJson(Map<String, dynamic> dados) =>
      DispositivoServidor(
        id: dados['id'] as String,
        nome: dados['nome'] as String,
        ip: dados['ip'] as String? ?? '',
        situacao: dados['situacao'] as String,
        conexoes: dados['conexoes'] as int? ?? 0,
        pingMs: dados['ping_ms'] as int?,
        versao: dados['versao'] as String? ?? '',
        sistema: dados['sistema'] as String? ?? '',
        primeiroAcesso: dados['primeiro_acesso'] as int? ?? 0,
        ultimoAcesso: dados['ultimo_acesso'] as int? ?? 0,
        ultimoOperador: dados['ultimo_operador'] as String? ?? '',
      );

  final String id;
  final String nome;
  final String ip;
  final String situacao;
  final int conexoes;
  final int? pingMs;
  final String versao;
  final String sistema;
  final int primeiroAcesso;
  final int ultimoAcesso;
  final String ultimoOperador;

  bool get conectado => situacao == 'liberado' && conexoes > 0;
  bool get pendente => situacao == 'pendente';
  bool get bloqueado => situacao == 'bloqueado';

  String get estado => switch (situacao) {
    'pendente' => 'Aguardando aprovação',
    'bloqueado' => 'Bloqueado',
    _ => conectado ? 'Conectado' : 'Desconectado',
  };

  String? get ping => conectado
      ? switch (pingMs) {
          null => null,
          0 => '<1 ms',
          final ms => '$ms ms',
        }
      : null;

  /// Ordem do mapa e da lista: conectados, aguardando, desconectados e bloqueados.
  int get prioridade => conectado
      ? 0
      : pendente
      ? 1
      : bloqueado
      ? 3
      : 2;

  @override
  bool operator ==(Object outro) =>
      outro is DispositivoServidor &&
      outro.id == id &&
      outro.nome == nome &&
      outro.ip == ip &&
      outro.situacao == situacao &&
      outro.conexoes == conexoes &&
      outro.pingMs == pingMs &&
      outro.versao == versao &&
      outro.sistema == sistema &&
      outro.ultimoAcesso == ultimoAcesso &&
      outro.ultimoOperador == ultimoOperador;

  @override
  int get hashCode => Object.hash(id, situacao, conexoes, pingMs, ultimoAcesso);
}

/// Cores do mapa: o fundo escuro fica igual no tema claro e no escuro.
abstract final class CoresMapa {
  static const fundo = Color(0xFF12141D);
  static const ponto = Color(0xFF2E3346);
  static const no = Color(0xFF1C2030);
  static const borda = Color(0xFF30364A);
  static const icone = Color(0xFF262B3D);
  static const texto = Color(0xFFEEF1FA);
  static const apoio = Color(0xFF9AA3BA);
  static const conectado = Color(0xFF3DD68C);
  static const pendente = Color(0xFFF0A04B);
  static const desligado = Color(0xFF6B7389);
  static const bloqueado = Color(0xFFEF6461);
}

/// Mapa dos computadores: o servidor no centro e cada computador ligado a ele. Arraste para
/// mover, use a roda do mouse ou a pinça do touchpad para aproximar ou afastar.
class MapaComputadores extends StatefulWidget {
  const MapaComputadores({
    super.key,
    required this.computadores,
    required this.ativo,
    required this.situacaoServidor,
    this.porta,
  });

  final List<DispositivoServidor> computadores;

  /// O serviço está recebendo conexões.
  final bool ativo;
  final String situacaoServidor;
  final int? porta;

  @override
  State<MapaComputadores> createState() => _MapaComputadoresState();
}

const _larguraNo = 232.0;
const _alturaNo = 58.0;
const _larguraServidor = 252.0;
const _alturaServidor = 66.0;
const _porColuna = 8;
const _passoY = 80.0;
const _distancia = 300.0;
const _passoColuna = 264.0;
const _margem = 40.0;
const _escalaMinima = 0.3;
const _escalaMaxima = 2.0;

/// Posições do mapa em coordenadas do "mundo", todas positivas.
class _Desenho {
  _Desenho(List<DispositivoServidor> computadores) {
    final lados = computadores.length > 6;
    final direita = <DispositivoServidor>[];
    final esquerda = <DispositivoServidor>[];
    for (var i = 0; i < computadores.length; i++) {
      (lados && i.isOdd ? esquerda : direita).add(computadores[i]);
    }
    final brutos = <(DispositivoServidor, Rect)>[];
    void colocar(List<DispositivoServidor> lista, double sentido) {
      for (var i = 0; i < lista.length; i++) {
        final coluna = i ~/ _porColuna;
        final naColuna = math.min(
          _porColuna,
          lista.length - coluna * _porColuna,
        );
        final linha = i % _porColuna;
        final y = (linha - (naColuna - 1) / 2) * _passoY;
        final x = sentido > 0
            ? _larguraServidor / 2 + _distancia + coluna * _passoColuna
            : -_larguraServidor / 2 -
                  _distancia -
                  coluna * _passoColuna -
                  _larguraNo;
        brutos.add((
          lista[i],
          Rect.fromLTWH(x, y - _alturaNo / 2, _larguraNo, _alturaNo),
        ));
      }
    }

    colocar(direita, 1);
    colocar(esquerda, -1);
    var limites = Rect.fromCenter(
      center: Offset.zero,
      width: _larguraServidor,
      height: _alturaServidor,
    );
    for (final (_, r) in brutos) {
      limites = limites.expandToInclude(r);
    }
    limites = limites.inflate(_margem);
    final deslocar = -limites.topLeft;
    tamanho = limites.size;
    servidor = Rect.fromCenter(
      center: deslocar,
      width: _larguraServidor,
      height: _alturaServidor,
    );
    nos = [for (final (pc, r) in brutos) (pc, r.shift(deslocar))];
    ligacoes = [
      for (final (pc, r) in nos)
        if (!pc.bloqueado) _Ligacao(pc, _curva(servidor, r)),
    ];
  }

  late final Size tamanho;
  late final Rect servidor;
  late final List<(DispositivoServidor, Rect)> nos;
  late final List<_Ligacao> ligacoes;

  static Path _curva(Rect servidor, Rect destino) {
    final aDireita = destino.center.dx > servidor.center.dx;
    final inicio = aDireita ? servidor.centerRight : servidor.centerLeft;
    final fim = aDireita ? destino.centerLeft : destino.centerRight;
    final dx = (fim.dx - inicio.dx) * 0.5;
    return Path()
      ..moveTo(inicio.dx, inicio.dy)
      ..cubicTo(inicio.dx + dx, inicio.dy, fim.dx - dx, fim.dy, fim.dx, fim.dy);
  }
}

class _Ligacao {
  _Ligacao(this.pc, Path curva) : medida = curva.computeMetrics().firstOrNull;
  final DispositivoServidor pc;
  final PathMetric? medida;
}

/// Zoom e deslocamento atuais: tela = mundo * escala + deslocamento.
class _Vista extends ChangeNotifier {
  double escala = 1;
  Offset deslocamento = Offset.zero;

  void definir(double novaEscala, Offset novoDeslocamento) {
    escala = novaEscala;
    deslocamento = novoDeslocamento;
    notifyListeners();
  }

  Matrix4 get matriz => Matrix4.identity()
    ..translateByDouble(deslocamento.dx, deslocamento.dy, 0, 1)
    ..scaleByDouble(escala, escala, 1, 1);
}

class _MapaComputadoresState extends State<MapaComputadores>
    with SingleTickerProviderStateMixin {
  final _vista = _Vista();

  /// Fase das linhas tracejadas, de 0 a 10 (o tamanho de um traço mais um vão).
  final _fase = ValueNotifier<double>(0);
  late final Ticker _relogio;
  Duration _ultimoQuadro = Duration.zero;
  late _Desenho _desenho;
  Size _area = Size.zero;
  bool _moveuAVista = false;
  double _escalaInicial = 1;
  Offset _pontoInicial = Offset.zero;

  @override
  void initState() {
    super.initState();
    _desenho = _Desenho(_ordenados(widget.computadores));
    _relogio = createTicker(_animar);
    _ajustarAnimacao();
  }

  static List<DispositivoServidor> _ordenados(
    List<DispositivoServidor> lista,
  ) => [...lista]
    ..sort((a, b) {
      final p = a.prioridade.compareTo(b.prioridade);
      return p != 0 ? p : a.nome.toLowerCase().compareTo(b.nome.toLowerCase());
    });

  @override
  void didUpdateWidget(MapaComputadores antigo) {
    super.didUpdateWidget(antigo);
    if (!_mesmaLista(antigo.computadores, widget.computadores)) {
      final antes = _desenho.tamanho;
      _desenho = _Desenho(_ordenados(widget.computadores));
      if (!_moveuAVista || antes != _desenho.tamanho) _enquadrar();
    }
    _ajustarAnimacao();
  }

  static bool _mesmaLista(
    List<DispositivoServidor> a,
    List<DispositivoServidor> b,
  ) {
    if (a.length != b.length) return false;
    for (var i = 0; i < a.length; i++) {
      if (a[i] != b[i]) return false;
    }
    return true;
  }

  /// Só anima quando há computador conectado: parado, o mapa não gasta nada.
  void _ajustarAnimacao() {
    final animar =
        widget.ativo && widget.computadores.any((pc) => pc.conectado);
    if (animar && !_relogio.isActive) {
      _ultimoQuadro = Duration.zero;
      _relogio.start();
    } else if (!animar && _relogio.isActive) {
      _relogio.stop();
    }
  }

  void _animar(Duration tempo) {
    // Cerca de 30 quadros por segundo bastam para o movimento e poupam o processador.
    if (tempo - _ultimoQuadro < const Duration(milliseconds: 33)) return;
    _ultimoQuadro = tempo;
    _fase.value = (tempo.inMilliseconds % 450) / 450 * 10;
  }

  @override
  void dispose() {
    _relogio.dispose();
    _fase.dispose();
    _vista.dispose();
    super.dispose();
  }

  void _enquadrar({bool manual = false}) {
    if (manual) _moveuAVista = false;
    if (_area.isEmpty) return;
    final tamanho = _desenho.tamanho;
    final escala = math
        .min(_area.width / tamanho.width, _area.height / tamanho.height)
        .clamp(_escalaMinima, 1.3);
    _vista.definir(
      escala,
      Offset(
        (_area.width - tamanho.width * escala) / 2,
        (_area.height - tamanho.height * escala) / 2,
      ),
    );
  }

  void _zoom(double fator, Offset ponto) {
    final escala = (_vista.escala * fator).clamp(_escalaMinima, _escalaMaxima);
    final proporcao = escala / _vista.escala;
    _moveuAVista = true;
    _vista.definir(escala, ponto - (ponto - _vista.deslocamento) * proporcao);
  }

  @override
  Widget build(BuildContext context) => ElementoLayoutGenerico(
    idLayout: 'Mapa.painel_servidor.conexoes',
    child: Ct(
      cor: CoresMapa.fundo,
      raio: BorderRadius.circular(16),
      recorte: Clip.antiAlias,
      child: LayoutBuilder(
        builder: (context, medidas) {
          final area = medidas.biggest;
          // Janela redimensionada: enquadra de novo, para nenhum computador ficar fora da tela.
          if (area != _area) {
            _area = area;
            WidgetsBinding.instance.addPostFrameCallback((_) {
              if (mounted) _enquadrar(manual: true);
            });
          }
          return Stack(
            children: [
              Positioned.fill(
                child: RepaintBoundary(
                  child: CustomPaint(painter: _Grade(_vista)),
                ),
              ),
              Positioned.fill(
                child: Listener(
                  onPointerSignal: (evento) {
                    // Com uma janela aberta por cima, a roda rola a janela, não o mapa.
                    if (evento is! PointerScrollEvent ||
                        ModalRoute.of(context)?.isCurrent == false) {
                      return;
                    }
                    GestureBinding.instance.pointerSignalResolver.register(
                      evento,
                      (_) => _zoom(
                        evento.scrollDelta.dy < 0 ? 1.12 : 1 / 1.12,
                        evento.localPosition,
                      ),
                    );
                  },
                  child: MouseRegion(
                    cursor: SystemMouseCursors.grab,
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onScaleStart: (detalhes) {
                        _escalaInicial = _vista.escala;
                        _pontoInicial =
                            (detalhes.localFocalPoint - _vista.deslocamento) /
                            _vista.escala;
                      },
                      onScaleUpdate: (detalhes) {
                        _moveuAVista = true;
                        final escala = (_escalaInicial * detalhes.scale).clamp(
                          _escalaMinima,
                          _escalaMaxima,
                        );
                        _vista.definir(
                          escala,
                          detalhes.localFocalPoint - _pontoInicial * escala,
                        );
                      },
                      child: ListenableBuilder(
                        listenable: _vista,
                        builder: (context, _) => Stack(
                          clipBehavior: Clip.none,
                          children: [
                            Positioned(
                              left: 0,
                              top: 0,
                              child: Transform(
                                transform: _vista.matriz,
                                child: SizedBox.fromSize(
                                  size: _desenho.tamanho,
                                  child: _mundo(),
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ),
                ),
              ),
              Positioned(left: 12, bottom: 12, child: _controles()),
              Positioned(right: 14, bottom: 12, child: _legenda()),
              if (widget.computadores.isEmpty)
                Positioned(
                  left: 0,
                  right: 0,
                  bottom: 48,
                  child: Center(
                    child: Tx(
                      widget.ativo
                          ? 'Os computadores aparecem aqui quando se conectam ao servidor.'
                          : 'O mapa mostra os computadores quando o servidor estiver em execução.',
                      cor: CoresMapa.apoio,
                      idLayout: 'Texto.painel_servidor.mapaVazio',
                    ),
                  ),
                ),
            ],
          );
        },
      ),
    ),
  );

  /// O que acompanha o zoom: as ligações por baixo e os computadores por cima.
  Widget _mundo() => Stack(
    clipBehavior: Clip.none,
    children: [
      Positioned.fill(
        child: RepaintBoundary(
          child: CustomPaint(
            painter: _Ligacoes(_desenho.ligacoes, _fase, widget.ativo),
          ),
        ),
      ),
      Positioned.fromRect(
        rect: _desenho.servidor,
        child: _NoServidor(
          ativo: widget.ativo,
          situacao: widget.situacaoServidor,
          porta: widget.porta,
        ),
      ),
      for (final (pc, r) in _desenho.nos)
        Positioned.fromRect(
          rect: r,
          child: _NoComputador(pc, servidorAtivo: widget.ativo),
        ),
    ],
  );

  Widget _controles() => Ct(
    cor: CoresMapa.no,
    borda: Border.all(color: CoresMapa.borda),
    raio: BorderRadius.circular(10),
    padding: const EdgeInsets.all(2),
    child: col(
      [
        BotaoIcone(
          Icons.add,
          cor: CoresMapa.texto,
          tamanho: 18,
          dica: 'Aproximar',
          idLayout: 'Botao.painel_servidor.mapa.aproximar',
          aoClicar: () => _zoom(1.25, _area.center(Offset.zero)),
        ),
        BotaoIcone(
          Icons.remove,
          cor: CoresMapa.texto,
          tamanho: 18,
          dica: 'Afastar',
          idLayout: 'Botao.painel_servidor.mapa.afastar',
          aoClicar: () => _zoom(1 / 1.25, _area.center(Offset.zero)),
        ),
        BotaoIcone(
          Icons.fit_screen_outlined,
          cor: CoresMapa.texto,
          tamanho: 18,
          dica: 'Mostrar todos',
          idLayout: 'Botao.painel_servidor.mapa.enquadrar',
          aoClicar: () => _enquadrar(manual: true),
        ),
      ],
      espaco: 0,
      idLayout: 'Grupo.painel_servidor.mapa.controles',
    ),
  );

  Widget _legenda() {
    Widget item(Color cor, String texto, String id) => lin(
      [
        Ct(largura: 8, altura: 8, forma: BoxShape.circle, cor: cor),
        Tx(
          texto,
          tam: Letra.apoio,
          cor: CoresMapa.apoio,
          idLayout: 'Texto.painel_servidor.mapa.legenda.$id',
        ),
      ],
      espaco: 6,
      idLayout: 'Grupo.painel_servidor.mapa.legenda.$id',
    );
    return lin(
      [
        item(CoresMapa.conectado, 'Conectado', 'conectado'),
        item(CoresMapa.pendente, 'Aguardando aprovação', 'pendente'),
        item(CoresMapa.desligado, 'Desconectado', 'desligado'),
        item(CoresMapa.bloqueado, 'Bloqueado', 'bloqueado'),
      ],
      espaco: 14,
      idLayout: 'Grupo.painel_servidor.mapa.legenda',
    );
  }
}

Color _corDoComputador(DispositivoServidor pc) => pc.conectado
    ? CoresMapa.conectado
    : pc.pendente
    ? CoresMapa.pendente
    : pc.bloqueado
    ? CoresMapa.bloqueado
    : CoresMapa.desligado;

class _NoServidor extends StatelessWidget {
  const _NoServidor({required this.ativo, required this.situacao, this.porta});

  final bool ativo;
  final String situacao;
  final int? porta;

  @override
  Widget build(BuildContext context) => _Cartao(
    icone: Icons.dns_outlined,
    nome: 'Servidor',
    detalhe: [if (porta != null) 'Porta $porta', situacao].join(' · '),
    cor: ativo ? CoresMapa.conectado : CoresMapa.desligado,
    destaque: true,
    dica: [
      'Baiacu NFS-e Server',
      if (porta != null) 'Porta $porta',
      situacao,
    ].join('\n'),
    id: 'servidor',
  );
}

class _NoComputador extends StatelessWidget {
  const _NoComputador(this.pc, {required this.servidorAtivo});

  final DispositivoServidor pc;
  final bool servidorAtivo;

  @override
  Widget build(BuildContext context) {
    final ping = pc.ping;
    return Opacity(
      opacity: pc.conectado || pc.pendente ? 1 : 0.62,
      child: _Cartao(
        icone: Icons.desktop_windows_outlined,
        nome: pc.nome,
        detalhe: [
          if (pc.ip.isNotEmpty) pc.ip,
          if (ping != null) ping else pc.estado,
        ].join(' · '),
        cor: _corDoComputador(pc),
        dica: [
          pc.nome,
          pc.estado,
          if (pc.ip.isNotEmpty) 'IP ${pc.ip}',
          if (ping != null) 'Ping $ping',
          if (pc.ultimoOperador.isNotEmpty)
            'Último usuário: ${pc.ultimoOperador}',
          if (pc.versao.isNotEmpty) 'Baiacu ${pc.versao}',
        ].join('\n'),
        id: 'computador',
      ),
    );
  }
}

class _Cartao extends StatelessWidget {
  const _Cartao({
    required this.icone,
    required this.nome,
    required this.detalhe,
    required this.cor,
    required this.dica,
    required this.id,
    this.destaque = false,
  });

  final IconData icone;
  final String nome;
  final String detalhe;
  final Color cor;
  final String dica;
  final String id;
  final bool destaque;

  @override
  Widget build(BuildContext context) => Ct(
    padding: const EdgeInsets.symmetric(horizontal: 10),
    cor: CoresMapa.no,
    borda: Border.all(
      color: destaque ? cor.withAlpha(140) : CoresMapa.borda,
      width: destaque ? 1.4 : 1,
    ),
    raio: BorderRadius.circular(10),
    dica: dica,
    child: lin(
      [
        Stack(
          clipBehavior: Clip.none,
          children: [
            Ct(
              largura: destaque ? 36 : 32,
              altura: destaque ? 36 : 32,
              alinhar: Alignment.center,
              cor: CoresMapa.icone,
              raio: BorderRadius.circular(8),
              child: Icon(
                icone,
                size: destaque ? 20 : 17,
                color: CoresMapa.texto,
              ),
            ),
            Positioned(
              right: -2,
              bottom: -2,
              child: Ct(
                largura: 10,
                altura: 10,
                forma: BoxShape.circle,
                cor: cor,
                borda: Border.all(color: CoresMapa.no, width: 2),
              ),
            ),
          ],
        ),
        Expanded(
          child: col(
            [
              Tx(
                nome,
                linhas: 1,
                corte: TextOverflow.ellipsis,
                peso: FontWeight.w600,
                cor: CoresMapa.texto,
                idLayout: 'Texto.painel_servidor.mapa.$id.nome',
              ),
              Tx(
                detalhe,
                linhas: 1,
                corte: TextOverflow.ellipsis,
                tam: Letra.apoio,
                cor: CoresMapa.apoio,
                idLayout: 'Texto.painel_servidor.mapa.$id.detalhe',
              ),
            ],
            espaco: 2,
            justa: true,
            idLayout: 'Grupo.painel_servidor.mapa.$id.textos',
          ),
        ),
      ],
      espaco: 10,
      idLayout: 'Grupo.painel_servidor.mapa.$id',
    ),
  );
}

/// Fundo pontilhado que acompanha o zoom e o deslocamento.
class _Grade extends CustomPainter {
  _Grade(this.vista) : super(repaint: vista);

  final _Vista vista;

  @override
  void paint(Canvas canvas, Size size) {
    final passo = 22 * vista.escala;
    if (passo < 6) return;
    final inicio = Offset(
      vista.deslocamento.dx % passo,
      vista.deslocamento.dy % passo,
    );
    final pontos = <Offset>[
      for (var y = inicio.dy; y < size.height; y += passo)
        for (var x = inicio.dx; x < size.width; x += passo) Offset(x, y),
    ];
    canvas.drawPoints(
      PointMode.points,
      pontos,
      Paint()
        ..color = CoresMapa.ponto
        ..strokeCap = StrokeCap.round
        ..strokeWidth = (1.6 * vista.escala).clamp(1.0, 2.4),
    );
  }

  @override
  bool shouldRepaint(_Grade antigo) => antigo.vista != vista;
}

/// Ligações entre o servidor e os computadores. As dos conectados andam do servidor para o
/// computador; as demais ficam paradas e apagadas.
class _Ligacoes extends CustomPainter {
  _Ligacoes(this.ligacoes, this.fase, this.ativo) : super(repaint: fase);

  final List<_Ligacao> ligacoes;
  final ValueNotifier<double> fase;
  final bool ativo;

  static const _traco = 5.0;
  static const _ciclo = 10.0;

  @override
  void paint(Canvas canvas, Size size) {
    final pincel = Paint()
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round;
    for (final ligacao in ligacoes) {
      final medida = ligacao.medida;
      if (medida == null) continue;
      final pc = ligacao.pc;
      final animada = ativo && pc.conectado;
      pincel
        ..color = animada
            ? CoresMapa.conectado
            : _corDoComputador(pc).withAlpha(pc.pendente ? 170 : 90)
        ..strokeWidth = animada ? 1.8 : 1.3;
      final inicio = animada ? fase.value - _ciclo : 0.0;
      for (var d = inicio; d < medida.length; d += _ciclo) {
        final de = math.max(0.0, d);
        final ate = math.min(medida.length, d + _traco);
        if (ate > de) canvas.drawPath(medida.extractPath(de, ate), pincel);
      }
    }
  }

  @override
  bool shouldRepaint(_Ligacoes antigo) =>
      antigo.ligacoes != ligacoes ||
      antigo.ativo != ativo ||
      antigo.fase != fase;
}
