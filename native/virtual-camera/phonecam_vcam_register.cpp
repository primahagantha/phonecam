/**
 * PhoneCam Unified Virtual Camera registration tool (Windows 10 & Windows 11).
 *
 * Dynamically detects Windows 11 Media Foundation virtual camera availability
 * at runtime via LoadLibraryW(L"mfsensorgroup.dll") + GetProcAddress
 * ("MFCreateVirtualCamera") with ZERO static dependency on mfsensorgroup.lib.
 *
 * - On Windows 11 (22H2+): registers PhoneCamVirtualCamera.dll (Media Foundation)
 *   by default, or PhoneCamDirectShowCam.dll when --directshow is passed.
 * - On Windows 10 (1809-22H2): automatically registers PhoneCamDirectShowCam.dll
 *   (user-mode DirectShow COM filter).
 *
 * Usage:
 *   phonecam-vcam-register.exe --register [--directshow]
 *   phonecam-vcam-register.exe register [--directshow]
 *   phonecam-vcam-register.exe --unregister
 *   phonecam-vcam-register.exe unregister
 *   phonecam-vcam-register.exe --status | status | --check
 */

#include <windows.h>
#include "phonecam/frame_shm.hpp"
#include "phonecam/camera_identity.hpp"
#include <dshow.h>
#include <mfapi.h>
#include <mferror.h>
#include <mfidl.h>
#include <mfvirtualcamera.h>
#include <oleauto.h>
#include <wchar.h>

#include <iostream>
#include <string>
#include <vector>

#pragma comment(lib, "mfplat.lib")
#pragma comment(lib, "mf.lib")
#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")
#pragma comment(lib, "strmiids.lib")
#pragma comment(lib, "advapi32.lib")

namespace {

inline constexpr const wchar_t* kClsidMfVirtualCameraString =
    L"{B7593649-C791-4966-9321-7B8B1CE54D38}";
inline constexpr const wchar_t* kClsidDirectShowCameraString =
    L"{C84A21E7-4F3B-4E91-9A2D-6D7E5C1B8A42}";
inline constexpr const wchar_t* kVirtualCameraFriendlyName = L"CamWisp Camera";

using PFN_MFCreateVirtualCamera = HRESULT(STDAPICALLTYPE*)(
    MFVirtualCameraType type,
    MFVirtualCameraLifetime lifetime,
    MFVirtualCameraAccess access,
    LPCWSTR friendlyName,
    LPCWSTR sourceId,
    const GUID* categories,
    ULONG categoryCount,
    IMFVirtualCamera** virtualCamera);

using PFN_MFIsVirtualCameraTypeSupported = HRESULT(STDAPICALLTYPE*)(
    MFVirtualCameraType type,
    BOOL* supported);

using PFN_DllRegisterServer = HRESULT(STDAPICALLTYPE*)();
using PFN_DllUnregisterServer = HRESULT(STDAPICALLTYPE*)();

struct MfVirtualCameraApi {
  HMODULE module = nullptr;
  PFN_MFCreateVirtualCamera createVirtualCamera = nullptr;
  PFN_MFIsVirtualCameraTypeSupported isTypeSupported = nullptr;

  MfVirtualCameraApi() {
    module = LoadLibraryW(L"mfsensorgroup.dll");
    if (module != nullptr) {
      createVirtualCamera = reinterpret_cast<PFN_MFCreateVirtualCamera>(
          GetProcAddress(module, "MFCreateVirtualCamera"));
      isTypeSupported = reinterpret_cast<PFN_MFIsVirtualCameraTypeSupported>(
          GetProcAddress(module, "MFIsVirtualCameraTypeSupported"));
    }
  }

  ~MfVirtualCameraApi() {
    if (module != nullptr) {
      FreeLibrary(module);
      module = nullptr;
    }
  }

  MfVirtualCameraApi(const MfVirtualCameraApi&) = delete;
  MfVirtualCameraApi& operator=(const MfVirtualCameraApi&) = delete;

  bool HasSymbols() const {
    return module != nullptr && createVirtualCamera != nullptr;
  }

  bool IsSoftwareCameraSupported() const {
    if (!HasSymbols()) return false;
    HRESULT hr = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    if (FAILED(hr)) return false;

    BOOL supported = FALSE;
    if (isTypeSupported != nullptr) {
      hr = isTypeSupported(MFVirtualCameraType_SoftwareCameraSource, &supported);
      if (FAILED(hr)) supported = FALSE;
    } else {
      // If MFCreateVirtualCamera exists without MFIsVirtualCameraTypeSupported,
      // treat MF virtual camera as available.
      supported = TRUE;
    }
    MFShutdown();
    return supported == TRUE;
  }
};

std::wstring GetModuleDir() {
  wchar_t buffer[MAX_PATH] = {0};
  const DWORD len = GetModuleFileNameW(nullptr, buffer, MAX_PATH);
  if (len > 0 && len < MAX_PATH) {
    std::wstring path(buffer, len);
    const size_t lastSlash = path.find_last_of(L"\\/");
    if (lastSlash != std::wstring::npos) {
      return path.substr(0, lastSlash);
    }
  }
  return L".";
}

bool FileExists(const std::wstring& path) {
  const DWORD attrs = GetFileAttributesW(path.c_str());
  return attrs != INVALID_FILE_ATTRIBUTES && !(attrs & FILE_ATTRIBUTE_DIRECTORY);
}

std::wstring GetMfDllPath() {
  return GetModuleDir() + L"\\PhoneCamVirtualCamera.dll";
}

std::wstring GetDirectShowDllPath() {
  return GetModuleDir() + L"\\PhoneCamDirectShowCam.dll";
}

bool ComServerKeyMatches(HKEY root, const std::wstring& subKey, const std::wstring& dllPath) {
  HKEY hKey = nullptr;
  if (RegOpenKeyExW(root, subKey.c_str(), 0, KEY_READ, &hKey) != ERROR_SUCCESS) return false;

  wchar_t existing[MAX_PATH] = {0};
  DWORD type = 0;
  DWORD size = sizeof(existing);
  const LSTATUS status = RegQueryValueExW(hKey, nullptr, nullptr, &type,
                                          reinterpret_cast<BYTE*>(existing), &size);
  RegCloseKey(hKey);

  if (status != ERROR_SUCCESS || type != REG_SZ) return false;
  return _wcsicmp(existing, dllPath.c_str()) == 0;
}

bool WriteComServerKey(HKEY root, const std::wstring& subKey, const std::wstring& dllPath) {
  HKEY hKey = nullptr;
  LSTATUS status = RegCreateKeyExW(
      root, subKey.c_str(), 0, nullptr,
      REG_OPTION_NON_VOLATILE, KEY_WRITE, nullptr, &hKey, nullptr);
  if (status != ERROR_SUCCESS) return false;

  status = RegSetValueExW(hKey, nullptr, 0, REG_SZ,
                          reinterpret_cast<const BYTE*>(dllPath.c_str()),
                          static_cast<DWORD>((dllPath.size() + 1) * sizeof(wchar_t)));
  if (status != ERROR_SUCCESS) {
    RegCloseKey(hKey);
    return false;
  }

  const wchar_t threadingModel[] = L"Both";
  RegSetValueExW(hKey, L"ThreadingModel", 0, REG_SZ,
                 reinterpret_cast<const BYTE*>(threadingModel),
                 sizeof(threadingModel));

  RegCloseKey(hKey);
  return true;
}

bool RegisterMfComServer(const std::wstring& dllPath) {
  std::wstring subKey = L"Software\\Classes\\CLSID\\";
  subKey += kClsidMfVirtualCameraString;
  subKey += L"\\InprocServer32";

  if (ComServerKeyMatches(HKEY_LOCAL_MACHINE, subKey, dllPath)) {
    std::wcout << L"COM server is already registered machine-wide for this DLL.\n";
    return true;
  }

  if (!WriteComServerKey(HKEY_LOCAL_MACHINE, subKey, dllPath)) {
    std::wstring existing;
    HKEY hKey = nullptr;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, subKey.c_str(), 0, KEY_READ, &hKey) == ERROR_SUCCESS) {
      wchar_t value[MAX_PATH] = {0};
      DWORD type = 0;
      DWORD size = sizeof(value);
      if (RegQueryValueExW(hKey, nullptr, nullptr, &type,
                           reinterpret_cast<BYTE*>(value), &size) == ERROR_SUCCESS &&
          type == REG_SZ) {
        existing = value;
      }
      RegCloseKey(hKey);
    }

    if (!existing.empty()) {
      std::wcerr << L"ERROR: the machine-wide registration already points at a different DLL:\n"
                 << L"         " << existing << L"\n"
                 << L"         This tool is trying to register:\n"
                 << L"         " << dllPath << L"\n"
                 << L"To change which copy owns the camera, run this tool as administrator.\n";
      return false;
    }

    std::wcerr << L"ERROR: could not write HKEY_LOCAL_MACHINE\\" << subKey << L" (Access is denied).\n"
               << L"The Frame Server runs as a service and can only load COM servers\n"
               << L"registered machine-wide. Re-run this tool as administrator.\n";
    return false;
  }

  WriteComServerKey(HKEY_CURRENT_USER, subKey, dllPath);
  return true;
}

bool UnregisterMfComServerKeys() {
  std::wstring subKey = L"Software\\Classes\\CLSID\\";
  subKey += kClsidMfVirtualCameraString;
  RegDeleteTreeW(HKEY_CURRENT_USER, subKey.c_str());

  const LSTATUS lmDel = RegDeleteTreeW(HKEY_LOCAL_MACHINE, subKey.c_str());
  if (lmDel == ERROR_SUCCESS || lmDel == ERROR_FILE_NOT_FOUND) {
    return true;
  }
  if (lmDel == ERROR_ACCESS_DENIED) {
    std::wcerr << L"ERROR: Media Foundation COM unregistration failed: Access is denied. "
                  L"Re-run as administrator.\n";
  } else {
    std::wcerr << L"WARNING: RegDeleteTreeW(HKLM\\" << subKey << L") failed with error "
               << lmDel << L"\n";
  }
  return false;
}

bool CheckComServerRegistered(const wchar_t* clsidString) {
  std::wstring subKey = L"Software\\Classes\\CLSID\\";
  subKey += clsidString;
  subKey += L"\\InprocServer32";

  HKEY hKey = nullptr;
  if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, subKey.c_str(), 0, KEY_READ, &hKey) == ERROR_SUCCESS) {
    RegCloseKey(hKey);
    return true;
  }
  return false;
}

struct ComInitGuard {
  HRESULT hr = E_FAIL;
  explicit ComInitGuard(DWORD coInit) : hr(CoInitializeEx(nullptr, coInit)) {}
  ~ComInitGuard() {
    if (SUCCEEDED(hr)) CoUninitialize();
  }
  ComInitGuard(const ComInitGuard&) = delete;
  ComInitGuard& operator=(const ComInitGuard&) = delete;
};

bool IsProcessElevated() {
  HANDLE token = nullptr;
  if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) {
    return false;
  }
  TOKEN_ELEVATION elev{};
  DWORD size = 0;
  const BOOL ok = GetTokenInformation(token, TokenElevation, &elev, sizeof(elev), &size);
  CloseHandle(token);
  return ok == TRUE && elev.TokenIsElevated != 0;
}

bool ContainsCaseInsensitive(const wchar_t* haystack, const wchar_t* needle) {
  if (!haystack || !needle || !*needle) return false;
  const size_t nLen = wcslen(needle);
  for (const wchar_t* p = haystack; *p != L'\0'; ++p) {
    if (_wcsnicmp(p, needle, nLen) == 0) return true;
  }
  return false;
}

bool MfDeviceIsEnumerable() {
  // A VIDCAP activation need not expose an MFT CLSID. Its symbolic link
  // can also contain only a software-device instance ID (Windows 11).
  const std::wstring key = std::wstring(L"Software\\Classes\\CLSID\\") +
                           kClsidMfVirtualCameraString + L"\\InprocServer32";
  wchar_t server[MAX_PATH] = {};
  DWORD bytes = sizeof(server);
  const bool serverPresent =
      RegGetValueW(HKEY_LOCAL_MACHINE, key.c_str(), nullptr, RRF_RT_REG_SZ,
                   nullptr, server, &bytes) == ERROR_SUCCESS && FileExists(server);
  HRESULT hr = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
  if (FAILED(hr)) return false;

  IMFAttributes* attributes = nullptr;
  bool found = false;

  hr = MFCreateAttributes(&attributes, 1);
  if (SUCCEEDED(hr) && attributes != nullptr) {
    attributes->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                        MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID);

    IMFActivate** devices = nullptr;
    UINT32 count = 0;
    hr = MFEnumDeviceSources(attributes, &devices, &count);
    if (SUCCEEDED(hr) && devices != nullptr) {
      for (UINT32 i = 0; i < count; ++i) {
        if (!found) {
          GUID clsid = GUID_NULL;
          CLSID expectedClsid = GUID_NULL;
          const bool haveExpected =
              SUCCEEDED(CLSIDFromString(kClsidMfVirtualCameraString, &expectedClsid));
          if (haveExpected &&
              SUCCEEDED(devices[i]->GetGUID(MFT_TRANSFORM_CLSID_Attribute, &clsid)) &&
              clsid == expectedClsid) {
            found = true;
          } else {
            wchar_t symLink[512] = {0};
            UINT32 symLen = 0;
            if (SUCCEEDED(devices[i]->GetString(
                    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                    symLink, 512, &symLen))) {
              if (ContainsCaseInsensitive(symLink, kClsidMfVirtualCameraString)) {
                found = true;
              }
            }
          }
          if (!found && serverPresent) {
            wchar_t name[256] = {};
            if (SUCCEEDED(devices[i]->GetString(MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
                                                 name, 256, nullptr))) {
              found = phonecam::MatchesMfCameraName(name, serverPresent);
            }
          }
        }
        devices[i]->Release();
      }
      CoTaskMemFree(devices);
    }
    attributes->Release();
  }

  MFShutdown();
  return found;
}

bool DirectShowDeviceIsEnumerable() {
  const HRESULT comHr = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  const bool needUninit = SUCCEEDED(comHr);
  if (FAILED(comHr) && comHr != RPC_E_CHANGED_MODE) {
    return false;
  }

  bool found = false;
  ICreateDevEnum* devEnum = nullptr;
  HRESULT hr = CoCreateInstance(CLSID_SystemDeviceEnum, nullptr, CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&devEnum));
  if (SUCCEEDED(hr) && devEnum != nullptr) {
    IEnumMoniker* enumMoniker = nullptr;
    hr = devEnum->CreateClassEnumerator(CLSID_VideoInputDeviceCategory, &enumMoniker, 0);
    if (hr == S_OK && enumMoniker != nullptr) {
      IMoniker* moniker = nullptr;
      while (enumMoniker->Next(1, &moniker, nullptr) == S_OK) {
        IPropertyBag* propBag = nullptr;
        if (SUCCEEDED(moniker->BindToStorage(nullptr, nullptr, IID_PPV_ARGS(&propBag))) &&
            propBag != nullptr) {
          VARIANT varClsid;
          VariantInit(&varClsid);
          if (SUCCEEDED(propBag->Read(L"CLSID", &varClsid, nullptr)) &&
              varClsid.vt == VT_BSTR && varClsid.bstrVal != nullptr) {
            if (_wcsicmp(varClsid.bstrVal, kClsidDirectShowCameraString) == 0) {
              found = true;
            }
          }
          VariantClear(&varClsid);
          propBag->Release();
        }
        moniker->Release();
        if (found) break;
      }
      enumMoniker->Release();
    }
    devEnum->Release();
  }

  if (needUninit) CoUninitialize();
  return found;
}

int RegisterDirectShow() {
  const std::wstring dllPath = GetDirectShowDllPath();
  if (!FileExists(dllPath)) {
    std::wcerr << L"ERROR: DirectShow virtual camera DLL not found: " << dllPath << L"\n";
    return 1;
  }

  std::wcout << L"Registering DirectShow virtual camera: " << dllPath << L" ...\n";
  HMODULE mod = LoadLibraryW(dllPath.c_str());
  if (mod == nullptr) {
    const DWORD err = GetLastError();
    std::wcerr << L"ERROR: Failed to load " << dllPath << L" (Win32 error " << err << L").\n";
    return 1;
  }

  auto regFn = reinterpret_cast<PFN_DllRegisterServer>(GetProcAddress(mod, "DllRegisterServer"));
  if (regFn == nullptr) {
    std::wcerr << L"ERROR: DllRegisterServer export not found in " << dllPath << L".\n";
    FreeLibrary(mod);
    return 1;
  }

  const HRESULT hr = regFn();
  FreeLibrary(mod);

  if (FAILED(hr)) {
    if (hr == E_ACCESSDENIED || hr == HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED)) {
      std::wcerr << L"ERROR: DirectShow registration failed: Access is denied (0x"
                 << std::hex << static_cast<unsigned long>(hr) << std::dec << L").\n"
                 << L"Re-run this tool as administrator to write HKEY_LOCAL_MACHINE.\n";
    } else {
      std::wcerr << L"ERROR: DirectShow DllRegisterServer failed: 0x"
                 << std::hex << static_cast<unsigned long>(hr) << std::dec << L"\n";
    }
    return 1;
  }

  if (DirectShowDeviceIsEnumerable()) {
    std::wcout << L"Successfully registered '" << kVirtualCameraFriendlyName
               << L"' via DirectShow (backend: directshow, device is enumerable).\n";
    return 0;
  }
  std::wcerr << L"Registered '" << kVirtualCameraFriendlyName
             << L"' via DirectShow, but device was not yet enumerated.\n";
  return 1;
}

int RegisterMediaFoundation(const MfVirtualCameraApi& mfApi) {
  const std::wstring dllPath = GetMfDllPath();
  if (!FileExists(dllPath)) {
    std::wcerr << L"ERROR: Media Foundation virtual camera DLL not found: " << dllPath << L"\n";
    return 1;
  }

  std::wcout << L"Registering Media Foundation COM in-proc server for " << dllPath << L" ...\n";
  if (!RegisterMfComServer(dllPath)) {
    std::wcerr << L"ERROR: Failed to register COM server in registry.\n";
    return 1;
  }
  std::wcout << L"COM server registered machine-wide (HKLM).\n";

  HRESULT hr = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
  if (FAILED(hr)) {
    std::wcerr << L"ERROR: MFStartup failed: 0x" << std::hex << hr << std::dec << L"\n";
    return 1;
  }

  const MFVirtualCameraAccess preferredAccess =
      IsProcessElevated() ? MFVirtualCameraAccess_AllUsers : MFVirtualCameraAccess_CurrentUser;
  IMFVirtualCamera* pVirtualCamera = nullptr;
  hr = mfApi.createVirtualCamera(
      MFVirtualCameraType_SoftwareCameraSource,
      MFVirtualCameraLifetime_System,
      preferredAccess,
      kVirtualCameraFriendlyName,
      kClsidMfVirtualCameraString,
      nullptr,
      0,
      &pVirtualCamera);
  if (FAILED(hr) && preferredAccess == MFVirtualCameraAccess_AllUsers &&
      (hr == E_ACCESSDENIED || hr == HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED))) {
    hr = mfApi.createVirtualCamera(
        MFVirtualCameraType_SoftwareCameraSource,
        MFVirtualCameraLifetime_System,
        MFVirtualCameraAccess_CurrentUser,
        kVirtualCameraFriendlyName,
        kClsidMfVirtualCameraString,
        nullptr,
        0,
        &pVirtualCamera);
  }

  if (FAILED(hr) || pVirtualCamera == nullptr) {
    std::wcerr << L"ERROR: MFCreateVirtualCamera failed: 0x" << std::hex << hr << std::dec << L"\n";
    MFShutdown();
    return 1;
  }

  hr = pVirtualCamera->Start(nullptr);
  if (FAILED(hr)) {
    std::wcerr << L"ERROR: IMFVirtualCamera::Start failed: 0x" << std::hex << hr << std::dec << L"\n";
    pVirtualCamera->Release();
    MFShutdown();
    return 1;
  }

  pVirtualCamera->Release();
  MFShutdown();

  // Device arrival can trail Start. Retry only registration, never --status.
  for (unsigned attempt = 0; attempt < 6; ++attempt) {
    if (attempt != 0) Sleep(200);
    if (!MfDeviceIsEnumerable()) continue;
    std::wcout << L"Successfully registered '" << kVirtualCameraFriendlyName
               << L"' via Media Foundation (backend: media_foundation, device is enumerable).\n";
    return 0;
  }
  std::wcerr << L"Registered '" << kVirtualCameraFriendlyName
             << L"', but the device is still not enumerable. Restart the app that\n"
             << L"was looking for it (OBS, Zoom, Chrome) so it re-enumerates.\n";
  return 1;
}

int DoRegister(bool forceDirectShow) {
  MfVirtualCameraApi mfApi;
  const bool mfSupported = !forceDirectShow && mfApi.IsSoftwareCameraSupported();

  const int regResult = mfSupported ? RegisterMediaFoundation(mfApi) : [&]() {
    if (forceDirectShow) {
      std::wcout << L"DirectShow backend explicitly requested (--directshow).\n";
    } else {
      std::wcout << L"Windows 11 Media Foundation virtual camera API not available on this OS; "
                    L"using Windows 10 DirectShow backend.\n";
    }
    return RegisterDirectShow();
  }();

  if (regResult != 0) {
    return regResult;
  }

  if (!phonecam::shm::EnsureFrameBufferPermissions()) {
    const std::string err = phonecam::shm::LastWriterError();
    std::cerr << "ERROR: could not configure frame buffer permissions: " << err << "\n";
    return 1;
  }
  return 0;
}

int DoUnregister() {
  std::wcout << L"Unregistering '" << kVirtualCameraFriendlyName << L"' ...\n";
  int exitCode = 0;

  // 1. Unregister Media Foundation virtual camera if supported on this OS.
  MfVirtualCameraApi mfApi;
  if (mfApi.HasSymbols()) {
    HRESULT hr = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    if (SUCCEEDED(hr)) {
      const MFVirtualCameraAccess scopes[] = {
          MFVirtualCameraAccess_CurrentUser,
          MFVirtualCameraAccess_AllUsers,
      };
      for (const MFVirtualCameraAccess scope : scopes) {
        if (scope == MFVirtualCameraAccess_AllUsers && !IsProcessElevated()) {
          continue;
        }
        IMFVirtualCamera* pVirtualCamera = nullptr;
        hr = mfApi.createVirtualCamera(
            MFVirtualCameraType_SoftwareCameraSource,
            MFVirtualCameraLifetime_System,
            scope,
            kVirtualCameraFriendlyName,
            kClsidMfVirtualCameraString,
            nullptr,
            0,
            &pVirtualCamera);
        if (SUCCEEDED(hr) && pVirtualCamera != nullptr) {
          pVirtualCamera->Stop();
          pVirtualCamera->Remove();
          pVirtualCamera->Release();
        }
      }
      MFShutdown();
    }
  }
  if (!UnregisterMfComServerKeys()) {
    exitCode = 1;
  }

  // 2. Unregister DirectShow virtual camera if present/registered.
  const bool dshowWasRegistered =
      CheckComServerRegistered(kClsidDirectShowCameraString) || DirectShowDeviceIsEnumerable();
  const std::wstring dshowDllPath = GetDirectShowDllPath();
  if (dshowWasRegistered && FileExists(dshowDllPath)) {
    HMODULE mod = LoadLibraryW(dshowDllPath.c_str());
    if (mod != nullptr) {
      auto unregFn =
          reinterpret_cast<PFN_DllUnregisterServer>(GetProcAddress(mod, "DllUnregisterServer"));
      if (unregFn != nullptr) {
        const HRESULT hr = unregFn();
        if (FAILED(hr)) {
          if (hr == E_ACCESSDENIED || hr == HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED)) {
            std::wcerr << L"ERROR: DirectShow unregistration failed: Access is denied. "
                          L"Re-run as administrator.\n";
            exitCode = 1;
          } else {
            std::wcerr << L"WARNING: DirectShow DllUnregisterServer returned 0x"
                       << std::hex << static_cast<unsigned long>(hr) << std::dec << L"\n";
          }
        }
      }
      FreeLibrary(mod);
    }
  }

  if (exitCode == 0) {
    std::wcout << L"Successfully unregistered '" << kVirtualCameraFriendlyName << L"'.\n";
  }
  return exitCode;
}

int DoStatus() {
  MfVirtualCameraApi mfApi;
  const bool mfAvailable = mfApi.IsSoftwareCameraSupported() && FileExists(GetMfDllPath());
  const bool mfComOk = CheckComServerRegistered(kClsidMfVirtualCameraString);
  const bool mfEnumerable = mfApi.HasSymbols() ? MfDeviceIsEnumerable() : false;

  const bool dshowAvailable = FileExists(GetDirectShowDllPath());
  const bool dshowComOk = CheckComServerRegistered(kClsidDirectShowCameraString);
  const bool dshowEnumerable = DirectShowDeviceIsEnumerable();

  const bool anyEnumerable = mfEnumerable || dshowEnumerable;
  const wchar_t* activeBackend = L"none";
  if (mfEnumerable) {
    activeBackend = L"media_foundation";
  } else if (dshowEnumerable) {
    activeBackend = L"directshow";
  }

  const wchar_t* preferredBackend = mfAvailable ? L"media_foundation" : L"directshow";

  std::wcout << L"Virtual camera status check for '" << kVirtualCameraFriendlyName << L"':\n";
  std::wcout << L"  backend: " << activeBackend << L"\n";
  std::wcout << L"  preferred_backend: " << preferredBackend << L"\n";
  std::wcout << L"  installed: " << (anyEnumerable ? L"yes" : L"no") << L"\n";
  std::wcout << L"  media_foundation_available: " << (mfAvailable ? L"yes" : L"no") << L"\n";
  std::wcout << L"  media_foundation_registered: " << (mfEnumerable ? L"yes" : L"no") << L"\n";
  std::wcout << L"  directshow_available: " << (dshowAvailable ? L"yes" : L"no") << L"\n";
  std::wcout << L"  directshow_registered: " << (dshowEnumerable ? L"yes" : L"no") << L"\n";
  std::wcout << L"  COM registration: " << ((mfComOk || dshowComOk) ? L"PRESENT" : L"NOT FOUND")
             << L"\n";
  std::wcout << L"  MF Software Camera Source support: "
             << (mfApi.IsSoftwareCameraSupported() ? L"SUPPORTED" : L"UNSUPPORTED") << L"\n";
  std::wcout << L"  DirectShow capture filter: " << (dshowEnumerable ? L"PRESENT" : L"NOT FOUND")
             << L"\n";
  std::wcout << L"  Device enumerable: " << (anyEnumerable ? L"YES" : L"NO") << L"\n";

  return anyEnumerable ? 0 : 1;
}

void PrintUsage() {
  std::cout << "CamWisp Virtual Camera Registrar (Windows 10 DirectShow & Windows 11 Media Foundation)\n"
               "Usage:\n"
               "  phonecam-vcam-register.exe --register [--directshow]\n"
               "  phonecam-vcam-register.exe register [--directshow]\n"
               "  phonecam-vcam-register.exe --unregister | unregister\n"
               "  phonecam-vcam-register.exe --status | status | --check\n";
}

}  // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    PrintUsage();
    return 0;
  }

  enum class Action { kNone, kRegister, kUnregister, kStatus, kHelp };
  Action action = Action::kNone;
  bool forceDirectShow = false;

  for (int i = 1; i < argc; ++i) {
    const std::string arg = argv[i];
    if (arg == "--register" || arg == "register" || arg == "-r") {
      action = Action::kRegister;
    } else if (arg == "--unregister" || arg == "unregister" || arg == "-u") {
      action = Action::kUnregister;
    } else if (arg == "--status" || arg == "status" || arg == "--check" || arg == "check" ||
               arg == "-s") {
      action = Action::kStatus;
    } else if (arg == "--directshow" || arg == "--dshow") {
      forceDirectShow = true;
    } else if (arg == "--help" || arg == "help" || arg == "-h") {
      action = Action::kHelp;
    } else {
      std::cerr << "Unknown argument: " << arg << "\n";
      return 1;
    }
  }

  if (action == Action::kNone && forceDirectShow) {
    action = Action::kRegister;
  }

  const ComInitGuard comInit(COINIT_MULTITHREADED);

  switch (action) {
    case Action::kRegister:
      return DoRegister(forceDirectShow);
    case Action::kUnregister:
      return DoUnregister();
    case Action::kStatus:
      return DoStatus();
    case Action::kHelp:
    case Action::kNone:
      PrintUsage();
      return 0;
  }
  return 1;
}
