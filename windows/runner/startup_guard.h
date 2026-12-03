#ifndef RUNNER_STARTUP_GUARD_H_
#define RUNNER_STARTUP_GUARD_H_

#include <windows.h>

// O modo normal é único na máquina. O cliente é único na sessão do Windows,
// inclusive quando várias sessões WTS usam o mesmo executável.
class Instancia {
 public:
  Instancia() = default;
  ~Instancia() { if (trava_) CloseHandle(trava_); }
  Instancia(const Instancia&) = delete;
  Instancia& operator=(const Instancia&) = delete;

  static const wchar_t* Titulo(bool cliente) {
    return cliente ? L"Baiacu NFS-e \u2014 Modo Cliente" : L"Baiacu NFS-e";
  }

  bool AbrirPainelServidor() {
    trava_ = CreateMutexW(nullptr, FALSE, L"Global\\BaiacuNFSe.PainelServidor.v1");
    return trava_ && GetLastError() != ERROR_ALREADY_EXISTS;
  }

  static void AvisarPainelServidor() {
    const auto titulo = L"Baiacu NFS-e Server";
    HWND anterior = FindWindowW(L"FLUTTER_RUNNER_WIN32_WINDOW", titulo);
    if (anterior) {
      ShowWindow(anterior, SW_RESTORE);
      SetForegroundWindow(anterior);
    } else {
      MessageBoxW(nullptr, L"Já existe um painel do Baiacu NFS-e Server neste computador, ou o Windows não conseguiu abrir a trava.", titulo, MB_OK | MB_ICONINFORMATION);
    }
  }

  bool Alternar(bool cliente, DWORD espera_ms = 0) {
    if (trava_ && cliente_ == cliente) return true;
    const auto nome = cliente ? L"Local\\BaiacuNFSe.Cliente.v1"
                              : L"Global\\BaiacuNFSe.Normal.v1";
    const auto limite = GetTickCount64() + espera_ms;
    for (;;) {
      HANDLE nova = CreateMutexW(nullptr, FALSE, nome);
      const DWORD erro = GetLastError();
      if (nova && erro != ERROR_ALREADY_EXISTS) {
        if (trava_) CloseHandle(trava_);
        trava_ = nova;
        cliente_ = cliente;
        return true;
      }
      if (nova) CloseHandle(nova);
      if (GetTickCount64() >= limite ||
          (erro != ERROR_ACCESS_DENIED && erro != ERROR_ALREADY_EXISTS)) return false;
      Sleep(250);
    }
  }

  static void Avisar(bool cliente) {
    HWND anterior = FindWindowW(L"FLUTTER_RUNNER_WIN32_WINDOW", Titulo(cliente));
    if (anterior) {
      ShowWindow(anterior, SW_RESTORE);
      SetForegroundWindow(anterior);
      return;
    }
    MessageBoxW(nullptr,
        cliente ? L"Não foi possível abrir outra janela no Modo Cliente nesta sessão do Windows."
                : L"O Modo Normal só pode ser aberto uma vez por computador. Para trabalhar com uma base compartilhada, use o atalho Modo Cliente.",
        Titulo(cliente), MB_OK | MB_ICONINFORMATION);
  }

 private:
  HANDLE trava_ = nullptr;
  bool cliente_ = false;
};
#endif
