#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>
#include <windows.h>
#include <shellapi.h>

#include <cstring>
#include <string>

#include "flutter_window.h"
#include "utils.h"
#include "startup_guard.h"

// Na instalacao do Baiacu NFS-e Server, o executavel da pasta "painel" so abre o painel, mesmo
// sem argumentos (o marcador fica ao lado dele).
static bool PainelInstalado() {
  std::wstring caminho(32768, L'\0');
  caminho.resize(::GetModuleFileNameW(nullptr, caminho.data(),
                                      static_cast<DWORD>(caminho.size())));
  const auto barra = caminho.find_last_of(L'\\');
  if (barra == std::wstring::npos) return false;
  caminho.resize(barra + 1);
  caminho += L"painel-servidor.marker";
  return ::GetFileAttributesW(caminho.c_str()) != INVALID_FILE_ATTRIBUTES;
}

static std::wstring Ambiente(const wchar_t* nome) {
  std::wstring valor(32768, L'\0');
  const DWORD tamanho =
      ::GetEnvironmentVariableW(nome, valor.data(), static_cast<DWORD>(valor.size()));
  if (tamanho == 0 || tamanho >= valor.size()) return L"";
  valor.resize(tamanho);
  return valor;
}

// Le o ultimo-acesso.json da pasta: true quando o ultimo modo foi o cliente. Sem o arquivo,
// devolve -1 (a proxima pasta da lista e consultada).
static int LerUltimoModo(const std::wstring& pasta) {
  HANDLE arquivo = ::CreateFileW((pasta + L"\\ultimo-acesso.json").c_str(), GENERIC_READ,
                                 FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                                 nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (arquivo == INVALID_HANDLE_VALUE) return -1;
  char texto[4096] = {};
  DWORD lidos = 0;
  const BOOL leu = ::ReadFile(arquivo, texto, sizeof(texto) - 1, &lidos, nullptr);
  ::CloseHandle(arquivo);
  return leu && strstr(texto, "\"modo\":\"cliente\"") != nullptr ? 1 : 0;
}

// Sem argumentos, o Baiacu abre no ultimo modo usado. A tela de acesso guarda a escolha em
// ultimo-acesso.json (sem espacos), na pasta do modo cliente: <pasta do programa>\cliente na
// portatil, que vai junto com a pasta, e %LOCALAPPDATA%\BaiacuNFSe na instalada (por usuario
// do Windows).
static bool UltimoModoCliente() {
#ifndef NDEBUG
  // Em desenvolvimento, cada "computador" simulado tem a propria pasta de perfis.
  const auto desenvolvimento = Ambiente(L"NFSE_PERFIS_CLIENTE");
  if (!desenvolvimento.empty()) return LerUltimoModo(desenvolvimento) == 1;
#endif
  std::wstring programa(32768, L'\0');
  programa.resize(::GetModuleFileNameW(nullptr, programa.data(),
                                       static_cast<DWORD>(programa.size())));
  const auto barra = programa.find_last_of(L'\\');
  if (barra == std::wstring::npos) return false;
  programa.resize(barra);
  const bool instalado =
      ::GetFileAttributesW((programa + L"\\installed.marker").c_str()) !=
      INVALID_FILE_ATTRIBUTES;
  if (instalado) {
    const auto local = Ambiente(L"LOCALAPPDATA");
    return !local.empty() && LerUltimoModo(local + L"\\BaiacuNFSe") == 1;
  }
#ifndef NDEBUG
  // Em desenvolvimento, a pasta "do programa" e a dos dados de desenvolvimento, como na tela.
  const auto raiz_dev = Ambiente(L"NFSE_RAIZ");
  if (!raiz_dev.empty()) return LerUltimoModo(raiz_dev + L"\\cliente") == 1;
#endif
  return LerUltimoModo(programa + L"\\cliente") == 1;
}

int APIENTRY wWinMain(_In_ HINSTANCE instance, _In_opt_ HINSTANCE prev,
                      _In_ wchar_t *command_line, _In_ int show_command) {
  auto arguments = GetCommandLineArguments();
  const bool probe = arguments.size() == 1 &&
                     arguments.front() == "--baiacu-validar-inicializacao";
  const bool painel_servidor = PainelInstalado() ||
                               (arguments.size() == 1 &&
                                arguments.front() == "--baiacu-painel-servidor");
  bool cliente = arguments.size() == 1 && arguments.front() == "--baiacu-cliente";
  if (arguments.empty() && !painel_servidor && UltimoModoCliente()) {
    cliente = true;
    arguments.push_back("--baiacu-cliente");
  }
  if (probe) {
    // Evita diálogos do Windows se uma DLL da versão candidata não carregar.
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
  }
  wchar_t oculta_env[8] = {};
  const bool oculta = probe ||
      (GetEnvironmentVariableW(L"NFSE_OCULTA", oculta_env, 8) > 0 && oculta_env[0] == L'1');
  // Não abre uma segunda sessão enquanto o serviço substitui os binários.
  wchar_t exe_path[32768] = {};
  GetModuleFileNameW(nullptr, exe_path, 32768);
  std::wstring directory(exe_path);
  directory.resize(directory.find_last_of(L'\\'));
  unsigned long long update_hash = 14695981039346656037ull;
  for (const wchar_t* c = exe_path; *c; ++c) {
    update_hash ^= static_cast<unsigned long long>((*c >= L'A' && *c <= L'Z') ? *c + 32 : *c);
    update_hash *= 1099511628211ull;
  }
  const std::wstring update_mutex = L"Global\\BaiacuNFSe.Update." + std::to_wstring(update_hash);
  HANDLE updating = OpenMutexW(SYNCHRONIZE, FALSE, update_mutex.c_str());
  const bool update_active = updating || GetLastError() == ERROR_ACCESS_DENIED;
  if (updating) CloseHandle(updating);
  const bool pending = GetFileAttributesW((directory + L"\\update.pending").c_str()) != INVALID_FILE_ATTRIBUTES;
  if (probe && (!update_active || !pending)) return EXIT_FAILURE;
  if (update_active && !probe) {
    if (!oculta) MessageBoxW(nullptr, L"Aguarde a atualização ou recuperação do Baiacu terminar.", L"Baiacu NFS-e", MB_OK | MB_ICONINFORMATION);
    return EXIT_SUCCESS;
  }
  if (!probe && GetFileAttributesW((directory + L"\\installed.marker").c_str()) != INVALID_FILE_ATTRIBUTES) {
    SC_HANDLE scm = OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT);
    if (scm) {
      SC_HANDLE service = OpenServiceW(scm, L"BaiacuNFSeUpdate", SERVICE_QUERY_STATUS);
      if (service) {
        SERVICE_STATUS status{};
        if (QueryServiceStatus(service, &status) && status.dwCurrentState != SERVICE_STOPPED) {
          CloseServiceHandle(service);
          CloseServiceHandle(scm);
          if (!oculta) MessageBoxW(nullptr, L"O Baiacu está sendo atualizado. Aguarde a conclusão; ele abrirá novamente.", L"Baiacu NFS-e", MB_OK | MB_ICONINFORMATION);
          return EXIT_SUCCESS;
        }
        CloseServiceHandle(service);
      }
      CloseServiceHandle(scm);
    }
  }
  wchar_t program_files[32768] = {};
  GetEnvironmentVariableW(L"ProgramW6432", program_files, 32768);
  if (program_files[0] == 0) GetEnvironmentVariableW(L"ProgramFiles", program_files, 32768);
  if (_wcsicmp(directory.c_str(), (std::wstring(program_files) + L"\\Baiacu NFS-e").c_str()) == 0 &&
      GetFileAttributesW((directory + L"\\installed.marker").c_str()) == INVALID_FILE_ATTRIBUTES) {
    MessageBoxW(nullptr, L"Esta instalação precisa ser migrada para o novo modelo de segurança.\n\nExecute o instalador atualizado (setup.exe). Ele preservará e migrará seus bancos para ProgramData.", L"Baiacu NFS-e", MB_OK | MB_ICONINFORMATION);
    return EXIT_SUCCESS;
  }
  if (pending && !probe) {
    const bool installed = GetFileAttributesW((directory + L"\\installed.marker").c_str()) != INVALID_FILE_ATTRIBUTES;
    if (MessageBoxW(nullptr, L"Uma atualização foi interrompida. O Baiacu precisa restaurar a versão anterior antes de abrir.\n\nDeseja recuperar agora?", L"Baiacu NFS-e", MB_OKCANCEL | MB_ICONINFORMATION) != IDOK) return EXIT_SUCCESS;
    const std::wstring helper = directory + L"\\service\\baiacu-atualizador.exe";
    SHELLEXECUTEINFOW info{};
    info.cbSize = sizeof(info);
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = installed ? L"runas" : L"open";
    info.lpFile = helper.c_str();
    info.lpParameters = L"--recover";
    info.nShow = SW_HIDE;
    // O recuperador precisa SUBSTITUIR este executável: esperar por ele aqui manteria o .exe em
    // uso e a recuperação falharia com "Acesso negado" (os error 5). Este processo sai já.
    info.fMask = 0;
    // Nem uma mensagem aqui: ela seguraria o processo. O recuperador avisa quando terminar.
    ShellExecuteExW(&info);
    return EXIT_SUCCESS;
  }
  wchar_t reabrir_env[8] = {};
  const bool reabrir = GetEnvironmentVariableW(L"NFSE_REABRIR", reabrir_env, 8) > 0 && reabrir_env[0] == L'1';
  SetEnvironmentVariableW(L"NFSE_REABRIR", nullptr);
  Instancia instancia;
  if (painel_servidor && !instancia.AbrirPainelServidor()) {
    if (!oculta) Instancia::AvisarPainelServidor();
    return EXIT_SUCCESS;
  }
  if (!probe && !painel_servidor && !instancia.Alternar(cliente, reabrir ? 20000 : 0)) {
    if (!oculta) Instancia::Avisar(cliente);
    return EXIT_SUCCESS;
  }
  // As DLLs do programa (Flutter, plugins, nucleo e Visual C++) moram em data\dll, nao ao lado do
  // executavel. O Windows tem de saber disso antes de a primeira delas ser pedida.
  {
    std::wstring pasta(32768, L'\0');
    pasta.resize(::GetModuleFileNameW(nullptr, pasta.data(),
                                      static_cast<DWORD>(pasta.size())));
    pasta.resize(pasta.find_last_of(L'\\'));
    ::SetDllDirectoryW((pasta + L"\\data\\dll").c_str());
  }

  // Attach to console when present (e.g., 'flutter run') or create a
  // new console when running with a debugger.
  if (!::AttachConsole(ATTACH_PARENT_PROCESS) && ::IsDebuggerPresent()) {
    CreateAndAttachConsole();
  }

  // Initialize COM, so that it is available for use in the library and/or
  // plugins.
  ::CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);

  // Os arquivos de execucao do Flutter ficam em "data" (app.so, icudtl.dat, flutter_assets).
  // Os bancos do usuario ficam em "database" (dados.db, dados.key, notas.db).
  flutter::DartProject project(directory + L"\\data");
  // Skia evita a inicializacao lenta do Impeller neste aplicativo Windows.
  project.set_impeller_switch(flutter::ImpellerSwitch::Disabled);

  project.set_dart_entrypoint_arguments(std::move(arguments));

  // NFSE_OCULTA=1 (conferencia de partida do compilar_exe.py): a janela nasce fora da tela e nunca e mostrada.
  FlutterWindow window(project, oculta, probe || painel_servidor ? nullptr : &instancia);
  Win32Window::Point origin(oculta ? -8000 : 10, oculta ? 40 : 10);
  Win32Window::Size size(oculta ? 1536 : 1280, oculta ? 830 : 720);
  if (!window.Create(painel_servidor ? L"Baiacu NFS-e Server" : Instancia::Titulo(cliente), origin, size)) {
    return EXIT_FAILURE;
  }
  window.SetQuitOnClose(true);

  ::MSG msg;
  while (::GetMessage(&msg, nullptr, 0, 0)) {
    ::TranslateMessage(&msg);
    ::DispatchMessage(&msg);
  }

  // Desmonta o motor do Flutter aqui, fora de qualquer callback de janela, e só depois o COM.
  window.Destroy();
  ::CoUninitialize();
  return EXIT_SUCCESS;
}
