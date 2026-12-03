#include "flutter_window.h"

#include <shellapi.h>

#include <cwchar>
#include <optional>

#include <flutter/standard_method_codec.h>

#include "flutter/generated_plugin_registrant.h"
#include "resource.h"

namespace {
constexpr UINT kEventoBandeja = WM_APP + 1;
constexpr UINT kIdIcone = 1;
constexpr int kSair = 1;
constexpr wchar_t kChaveInicializacao[] = L"Software\\Microsoft\\Windows\\CurrentVersion\\Run";
constexpr wchar_t kNomeInicializacao[] = L"BaiacuNFSe";

NOTIFYICONDATAW DadosDoIcone(HWND janela) {
  NOTIFYICONDATAW dados{};
  dados.cbSize = sizeof(dados);
  dados.hWnd = janela;
  dados.uID = kIdIcone;
  return dados;
}

LSTATUS ComandoInicializacao(std::wstring* comando) {
  wchar_t exe[32768] = {};
  const DWORD tamanho = GetModuleFileNameW(nullptr, exe, ARRAYSIZE(exe));
  if (tamanho == 0) return GetLastError();
  // O Run aceita uma linha de comando de até 260 caracteres, com espaço para o terminador.
  if (tamanho + 3 > MAX_PATH) return ERROR_FILENAME_EXCED_RANGE;
  *comando = L"\"" + std::wstring(exe, tamanho) + L"\"";
  return ERROR_SUCCESS;
}

LSTATUS LerInicializacao(const std::wstring& comando, bool* ativa) {
  wchar_t valor[MAX_PATH] = {};
  DWORD bytes = sizeof(valor);
  const LSTATUS status = RegGetValueW(HKEY_CURRENT_USER, kChaveInicializacao,
      kNomeInicializacao, RRF_RT_REG_SZ, nullptr, valor, &bytes);
  *ativa = status == ERROR_SUCCESS && _wcsicmp(comando.c_str(), valor) == 0;
  if (status == ERROR_FILE_NOT_FOUND || status == ERROR_MORE_DATA ||
      status == ERROR_UNSUPPORTED_TYPE) return ERROR_SUCCESS;
  return status;
}

LSTATUS GravarInicializacao(const std::wstring& comando, bool ativar, bool ativa) {
  if (ativar == ativa) return ERROR_SUCCESS;
  if (!ativar) {
    const LSTATUS status = RegDeleteKeyValueW(HKEY_CURRENT_USER,
        kChaveInicializacao, kNomeInicializacao);
    return status == ERROR_FILE_NOT_FOUND ? ERROR_SUCCESS : status;
  }
  HKEY chave = nullptr;
  LSTATUS status = RegCreateKeyExW(HKEY_CURRENT_USER, kChaveInicializacao,
      0, nullptr, 0, KEY_SET_VALUE, nullptr, &chave, nullptr);
  if (status != ERROR_SUCCESS) return status;
  status = RegSetValueExW(chave, kNomeInicializacao, 0, REG_SZ,
      reinterpret_cast<const BYTE*>(comando.c_str()),
      static_cast<DWORD>((comando.size() + 1) * sizeof(wchar_t)));
  RegCloseKey(chave);
  return status;
}
}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project, bool oculta, Instancia* instancia)
    : project_(project), oculta_(oculta), instancia_(instancia) {}

FlutterWindow::~FlutterWindow() {
  // Normalmente o wWinMain já chamou Destroy(). Aqui é só a garantia: o motor sai antes da janela.
  if (flutter_controller_) OnDestroy();
}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  mensagem_fechar_instalador_ = ::RegisterWindowMessageW(L"BaiacuNFSe.FecharParaInstalar.v1");
  mensagem_taskbar_criada_ = ::RegisterWindowMessageW(L"TaskbarCreated");
  janela_ = std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
      flutter_controller_->engine()->messenger(), "baiacu/janela",
      &flutter::StandardMethodCodec::GetInstance());
  janela_->SetMethodCallHandler([this](const auto& chamada, auto resposta) {
    if (chamada.method_name() == "versao") {
      const std::string versao = std::to_string(FLUTTER_VERSION_MAJOR) + "." +
          std::to_string(FLUTTER_VERSION_MINOR) + "." + std::to_string(FLUTTER_VERSION_PATCH) +
          "." + std::to_string(FLUTTER_VERSION_BUILD);
      resposta->Success(flutter::EncodableValue(versao));
      return;
    }
    if (chamada.method_name() == "alternarModo") {
      const auto* cliente = chamada.arguments() ? std::get_if<bool>(chamada.arguments()) : nullptr;
      const bool alterou = cliente && instancia_ && instancia_->Alternar(*cliente);
      if (alterou) SetWindowTextW(GetHandle(), Instancia::Titulo(*cliente));
      if (cliente && !alterou && !oculta_) Instancia::Avisar(*cliente);
      resposta->Success(flutter::EncodableValue(alterou));
      return;
    }
    const bool definir_inicio = chamada.method_name() == "definirInicializacaoAutomatica";
    if (definir_inicio || chamada.method_name() == "inicializacaoAutomatica") {
      const auto* ativar = chamada.arguments() ? std::get_if<bool>(chamada.arguments()) : nullptr;
      if (definir_inicio && !ativar) {
        resposta->Error("InicializacaoAutomatica", "Preferência de inicialização inválida.");
        return;
      }
      std::wstring comando;
      bool ativa = false;
      LSTATUS status = ComandoInicializacao(&comando);
      if (status == ERROR_SUCCESS) status = LerInicializacao(comando, &ativa);
      if (status == ERROR_SUCCESS && definir_inicio) {
        status = GravarInicializacao(comando, *ativar, ativa);
        if (status == ERROR_SUCCESS) ativa = *ativar;
      }
      if (status == ERROR_SUCCESS) {
        resposta->Success(flutter::EncodableValue(ativa));
      } else {
        resposta->Error("InicializacaoAutomatica", "O Windows não conseguiu acessar a preferência (código " + std::to_string(status) + ").");
      }
      return;
    }
    if (chamada.method_name() == "encerrar") {
      // A saída já foi confirmada e arrumada pelo Dart. O motor do Flutter NÃO pode ser
      // destruído aqui dentro (estamos numa resposta dele) nem dentro do WM_DESTROY de um
      // DestroyWindow: isso derrubava o programa com c000041d. A janela some na hora e o laço
      // de mensagens termina; o wWinMain desmonta o motor com calma, fora de qualquer callback.
      const HWND janela = GetHandle();
      if (janela != nullptr) {
        RemoverIcone(janela);
        ::ShowWindow(janela, SW_HIDE);
      }
      resposta->Success(flutter::EncodableValue(true));
      ::PostQuitMessage(0);
      return;
    }
    if (chamada.method_name() != "ocultarNaBandeja") {
      resposta->NotImplemented();
      return;
    }
    const HWND janela = GetHandle();
    if (janela == nullptr || oculta_) {
      resposta->Success(flutter::EncodableValue(false));
      return;
    }
    if (!na_bandeja_ && AdicionarIcone(janela)) {
      na_bandeja_ = true;
      ::ShowWindow(janela, SW_HIDE);
    }
    resposta->Success(flutter::EncodableValue(na_bandeja_));
  });

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    if (oculta_) {
      return;
    }
    ::ShowWindow(GetHandle(), SW_SHOWMAXIMIZED);
    ::UpdateWindow(GetHandle());
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  if (na_bandeja_ && GetHandle() != nullptr) {
    RemoverIcone(GetHandle());
  }
  janela_.reset();
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

bool FlutterWindow::AdicionarIcone(HWND window) {
  auto dados = DadosDoIcone(window);
  dados.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
  dados.uCallbackMessage = kEventoBandeja;
  dados.hIcon = ::LoadIconW(::GetModuleHandleW(nullptr),
                            MAKEINTRESOURCEW(IDI_APP_ICON));
  // O Shell identifica o ícone pelo par (HWND, uID). Cada janela tem seu próprio HWND.
  swprintf_s(dados.szTip, L"Baiacu NFS-e \u00b7 janela %lu", GetCurrentProcessId());
  if (dados.hIcon == nullptr || !::Shell_NotifyIconW(NIM_ADD, &dados)) {
    return false;
  }
  dados.uVersion = NOTIFYICON_VERSION_4;
  if (::Shell_NotifyIconW(NIM_SETVERSION, &dados)) {
    return true;
  }
  ::Shell_NotifyIconW(NIM_DELETE, &dados);
  return false;
}

void FlutterWindow::RemoverIcone(HWND window) {
  if (!na_bandeja_) return;
  na_bandeja_ = false;
  auto dados = DadosDoIcone(window);
  ::Shell_NotifyIconW(NIM_DELETE, &dados);
}

void FlutterWindow::RestaurarDaBandeja(HWND window) {
  RemoverIcone(window);
  ::ShowWindow(window, ::IsIconic(window) ? SW_RESTORE : SW_SHOW);
  ::SetForegroundWindow(window);
}

void FlutterWindow::MostrarMenuDaBandeja(HWND window) {
  const HMENU menu = ::CreatePopupMenu();
  if (menu == nullptr) return;
  if (!::AppendMenuW(menu, MF_STRING, kSair, L"Sair")) {
    ::DestroyMenu(menu);
    return;
  }
  POINT posicao{};
  ::GetCursorPos(&posicao);
  ::SetForegroundWindow(window);
  // Encosta a borda inferior do menu no cursor: abre logo acima do clique, como os menus de
  // bandeja do próprio Windows. Sem TPM_WORKAREA: ela empurrava o menu para cima da barra de
  // tarefas e o "Sair" ficava longe do ícone. O Windows ainda o mantém dentro do monitor.
  const UINT acao = ::TrackPopupMenuEx(
      menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON |
                TPM_RIGHTALIGN | TPM_BOTTOMALIGN,
      posicao.x, posicao.y, window, nullptr);
  ::DestroyMenu(menu);
  ::PostMessageW(window, WM_NULL, 0, 0);
  if (!na_bandeja_) return;
  if (acao == kSair && janela_) {
    RestaurarDaBandeja(window);
    janela_->InvokeMethod("sairDaBandeja", nullptr);
  } else {
    auto dados = DadosDoIcone(window);
    ::Shell_NotifyIconW(NIM_SETFOCUS, &dados);
  }
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  if (mensagem_fechar_instalador_ != 0 && message == mensagem_fechar_instalador_) {
    if (janela_) janela_->InvokeMethod("fecharParaInstalar", nullptr);
    return 0;
  }
  if (mensagem_taskbar_criada_ != 0 && message == mensagem_taskbar_criada_) {
    if (na_bandeja_ && !AdicionarIcone(hwnd)) RestaurarDaBandeja(hwnd);
    return 0;
  }
  if (message == kEventoBandeja && HIWORD(lparam) == kIdIcone) {
    if (na_bandeja_) {
      switch (LOWORD(lparam)) {
        case WM_LBUTTONUP:
        case NIN_SELECT:
        case NIN_KEYSELECT:
          RestaurarDaBandeja(hwnd);
          break;
        case WM_CONTEXTMENU:
          MostrarMenuDaBandeja(hwnd);
          break;
      }
    }
    return 0;
  }
  if (message == WM_DESTROY) RemoverIcone(hwnd);
  if (na_bandeja_ && message == WM_WINDOWPOSCHANGED &&
      (reinterpret_cast<const WINDOWPOS*>(lparam)->flags & SWP_SHOWWINDOW)) {
    RemoverIcone(hwnd);
  }

  // Give Flutter, including plugins, an opportunity to handle window messages.
  if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  switch (message) {
    case WM_GETMINMAXINFO: {
      // Tamanho minimo da janela: 900 x 640 (pontos logicos).
      const double escala = ::GetDpiForWindow(hwnd) / 96.0;
      auto* info = reinterpret_cast<MINMAXINFO*>(lparam);
      info->ptMinTrackSize.x = static_cast<LONG>(900 * escala);
      info->ptMinTrackSize.y = static_cast<LONG>(640 * escala);
      return 0;
    }
    case WM_FONTCHANGE:
      flutter_controller_->engine()->ReloadSystemFonts();
      break;
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
