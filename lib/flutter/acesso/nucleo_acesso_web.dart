export '../canal_nucleo.dart' show ErroNucleo;

/// A tela de login do painel fornece sua própria operação de autenticação.
abstract final class Nucleo {
  static const modoCliente = false;
  static const String? baseServidor = null;

  static Future<T> chamar<T>(
    String metodo, [
    Map<String, Object?> dados = const {},
  ]) => Future.error(UnsupportedError(metodo));

  static T ja<T>(String metodo, [Map<String, Object?> dados = const {}]) =>
      throw UnsupportedError(metodo);
}

abstract final class Preferencias {
  static Future<String> ler(String chave) async => '';
}
