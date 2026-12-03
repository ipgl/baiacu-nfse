const tamanhoCodigo = 2;

/// Só letras sem acento e algarismos, em maiúsculas.
String mascaraCodigo(String s) =>
    s.toUpperCase().replaceAll(RegExp('[^A-Z0-9]'), '');

const explicacaoCodigo =
    'Para autorizar uma ação, digite o código seguido da senha, sem espaço. Exemplo: código AD e senha Baiacu@26 viram ADBaiacu@26.';
