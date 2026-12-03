import 'package:flutter/services.dart';

import '../escala.dart';
import 'app_painel.dart';
import 'plataforma_painel_web.dart';
import 'vigia_desenho_web.dart';

Future<void> main() async {
  prepararNavegador();
  LigacaoComEscala.iniciar();
  final layout = await rootBundle.loadString('configs/layout_visual.json');
  abrirAppPainel(raiz: '', layout: layout);
  // Se o navegador parar de desenhar a tela (perdeu o WebGL), a página recarrega sozinha.
  VigiaDoDesenho.iniciar();
}
