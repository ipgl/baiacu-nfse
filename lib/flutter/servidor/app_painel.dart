import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:flutter/material.dart';
import 'package:flutter_localizations/flutter_localizations.dart';

import '../editor_layout.dart';
import '../escala.dart';
import '../tema.dart';
import '../trilha.dart';
import 'painel_servidor.dart';

void abrirAppPainel({required String raiz, String? layout}) {
  Trilha.instalar(registrarTelaDoPainel);
  Trilha.tela = 'Painel do servidor';
  runApp(
    MaterialApp(
      debugShowCheckedModeBanner: false,
      title: 'Baiacu NFS-e Server',
      theme: kIsWeb
          ? temaApp(plataforma: TargetPlatform.windows, fonte: 'Selawik')
          : temaApp(),
      locale: const Locale('pt', 'BR'),
      supportedLocales: const [Locale('pt', 'BR')],
      localizationsDelegates: GlobalMaterialLocalizations.delegates,
      builder: (context, child) => EditorLayout(
        raiz: raiz,
        conteudo: layout,
        child: NaEscala(child: child!),
      ),
      home: const PainelServidor(),
    ),
  );
}
