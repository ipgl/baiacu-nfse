import 'dart:async';

import 'package:flutter/material.dart';

import '../acesso/canal_servidor.dart';
import '../kit/flet.dart';

/// Mede o tempo de ida e volta de uma resposta curta na conexão da sessão.
class IndicadorConexaoCliente extends StatefulWidget {
  const IndicadorConexaoCliente({super.key, required this.canal});

  final ConexaoServidor? canal;

  @override
  State<IndicadorConexaoCliente> createState() =>
      _IndicadorConexaoClienteState();
}

class _IndicadorConexaoClienteState extends State<IndicadorConexaoCliente> {
  Timer? _timer;
  int? _ping;
  bool _medindo = false;
  bool _semResposta = false;
  int _geracao = 0;

  @override
  void initState() {
    super.initState();
    _acompanhar();
  }

  @override
  void didUpdateWidget(IndicadorConexaoCliente antigo) {
    super.didUpdateWidget(antigo);
    if (antigo.canal != widget.canal) _acompanhar();
  }

  void _acompanhar() {
    _timer?.cancel();
    final geracao = ++_geracao;
    final canal = widget.canal;
    _ping = null;
    _medindo = false;
    _semResposta = canal == null;
    if (canal == null) return;
    unawaited(_medir(canal, geracao));
    _timer = Timer.periodic(const Duration(seconds: 10), (_) {
      unawaited(_medir(canal, geracao));
    });
    unawaited(
      canal.fim.then((_) {
        if (!mounted || geracao != _geracao) return;
        _timer?.cancel();
        _geracao++;
        setState(() {
          _ping = null;
          _semResposta = true;
        });
      }),
    );
  }

  Future<void> _medir(ConexaoServidor canal, int geracao) async {
    if (_medindo) return;
    _medindo = true;
    final tempo = Stopwatch()..start();
    int? ping;
    try {
      await canal
          .chamar<Object?>('identidade')
          .timeout(const Duration(seconds: 3));
      ping = tempo.elapsedMilliseconds;
    } catch (_) {
      // A próxima leitura usa a mesma sessão se a conexão continuar aberta.
    }
    if (!mounted || geracao != _geracao) return;
    _medindo = false;
    if (_ping == ping && _semResposta == (ping == null)) return;
    setState(() {
      _ping = ping;
      _semResposta = ping == null;
    });
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final tema = Theme.of(context);
    final esquema = tema.colorScheme;
    final ping = _ping;
    final (icone, cor, qualidade) = switch (ping) {
      final int ms when ms < 100 => (
        Icons.wifi,
        Colors.green.shade700,
        'Resposta rápida',
      ),
      final int ms when ms < 300 => (
        Icons.network_wifi_2_bar,
        Colors.orange.shade800,
        'Resposta moderada',
      ),
      int() => (Icons.network_wifi_1_bar, esquema.error, 'Resposta lenta'),
      null when _semResposta => (
        Icons.wifi_off,
        esquema.error,
        'Servidor sem resposta',
      ),
      null => (Icons.wifi, tema.disabledColor, 'Medindo conexão'),
    };
    final medida = switch (ping) {
      null => _semResposta ? 'sem resposta' : 'medindo…',
      0 => '<1 ms',
      _ => '$ping ms',
    };
    return comDica(
      '$qualidade. Tempo de resposta do servidor.',
      Ct(
        idLayout: 'Caixa.casca.conexaoCliente',
        cor: Color.alphaBlend(esquema.primary.withAlpha(13), esquema.surface),
        borda: Border.all(color: esquema.outlineVariant),
        raio: BorderRadius.circular(10),
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        child: lin(
          [
            Icon(icone, size: 20, color: cor, semanticLabel: qualidade),
            col(
              [
                Tx(
                  'Conexão ao Servidor',
                  peso: FontWeight.w600,
                  idLayout: 'Texto.casca.modoCliente',
                ),
                // O número muda a cada 10 s: no log vai a faixa (rápida, moderada, lenta).
                ForaDaTrilha(
                  resumo: 'Ping: $qualidade',
                  child: Tx(
                    'Ping: $medida',
                    tam: Letra.apoio,
                    cor: cor,
                    idLayout: 'Texto.casca.pingCliente',
                  ),
                ),
              ],
              justa: true,
              espaco: 1,
              idLayout: 'Grupo.casca.rotulosConexaoCliente',
            ),
          ],
          justa: true,
          espaco: 8,
          idLayout: 'Grupo.casca.conexaoCliente',
        ),
      ),
    );
  }
}
