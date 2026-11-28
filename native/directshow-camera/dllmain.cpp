#include "phonecam_dshow_camera.hpp"

#include <windows.h>
#include <olectl.h>

#include <new>
#include <string>

namespace {

HMODULE g_hModule = nullptr;

std::wstring GetCurrentDllPath() {
  wchar_t buffer[MAX_PATH] = {0};
  const DWORD len = GetModuleFileNameW(g_hModule, buffer, MAX_PATH);
  if (len > 0 && len < MAX_PATH) {
    return std::wstring(buffer, len);
  }
  return L"";
}

LSTATUS WriteComClassKeys(HKEY root, const std::wstring& dllPath) {
  const std::wstring clsidKey =
      std::wstring(L"Software\\Classes\\CLSID\\") +
      phonecam::dshow::kClsidDirectShowCameraString;

  HKEY hClsid = nullptr;
  LSTATUS status = RegCreateKeyExW(
      root, clsidKey.c_str(), 0, nullptr,
      REG_OPTION_NON_VOLATILE, KEY_WRITE, nullptr, &hClsid, nullptr);
  if (status != ERROR_SUCCESS) return status;

  const std::wstring name = phonecam::dshow::kDirectShowCameraFriendlyName;
  RegSetValueExW(hClsid, nullptr, 0, REG_SZ,
                 reinterpret_cast<const BYTE*>(name.c_str()),
                 static_cast<DWORD>((name.size() + 1) * sizeof(wchar_t)));

  HKEY hInproc = nullptr;
  status = RegCreateKeyExW(
      hClsid, L"InprocServer32", 0, nullptr,
      REG_OPTION_NON_VOLATILE, KEY_WRITE, nullptr, &hInproc, nullptr);
  RegCloseKey(hClsid);
  if (status != ERROR_SUCCESS) return status;

  status = RegSetValueExW(
      hInproc, nullptr, 0, REG_SZ,
      reinterpret_cast<const BYTE*>(dllPath.c_str()),
      static_cast<DWORD>((dllPath.size() + 1) * sizeof(wchar_t)));
  if (status == ERROR_SUCCESS) {
    const wchar_t threadingModel[] = L"Both";
    status = RegSetValueExW(
        hInproc, L"ThreadingModel", 0, REG_SZ,
        reinterpret_cast<const BYTE*>(threadingModel),
        sizeof(threadingModel));
  }
  RegCloseKey(hInproc);
  return status;
}

}  // namespace

BOOL APIENTRY DllMain(HMODULE hModule, DWORD dwReason, LPVOID lpReserved) {
  (void)lpReserved;
  if (dwReason == DLL_PROCESS_ATTACH) {
    g_hModule = hModule;
    DisableThreadLibraryCalls(hModule);
  }
  return TRUE;
}

STDAPI DllCanUnloadNow() {
  return phonecam::dshow::CanUnloadNow() ? S_OK : S_FALSE;
}

_Check_return_
STDAPI DllGetClassObject(_In_ REFCLSID rclsid, _In_ REFIID riid, _Outptr_ LPVOID* ppv) {
  if (!ppv) return E_POINTER;
  *ppv = nullptr;

  if (rclsid == phonecam::dshow::CLSID_PhoneCamDirectShowCamera) {
    auto* factory = new (std::nothrow) phonecam::dshow::PhoneCamDShowClassFactory();
    if (!factory) return E_OUTOFMEMORY;
    const HRESULT hr = factory->QueryInterface(riid, ppv);
    factory->Release();
    return hr;
  }

  return CLASS_E_CLASSNOTAVAILABLE;
}

STDAPI DllRegisterServer() {
  const std::wstring dllPath = GetCurrentDllPath();
  if (dllPath.empty()) return E_FAIL;

  // Register COM class machine-wide (HKLM) so DirectShow hosts & filter mapper resolve it.
  const LSTATUS lmStatus = WriteComClassKeys(HKEY_LOCAL_MACHINE, dllPath);
  if (lmStatus != ERROR_SUCCESS) {
    return HRESULT_FROM_WIN32(lmStatus);
  }
  // Also populate HKCU for per-user lookup convenience.
  WriteComClassKeys(HKEY_CURRENT_USER, dllPath);

  const HRESULT comInit = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  const bool needUninit = SUCCEEDED(comInit);
  if (FAILED(comInit) && comInit != RPC_E_CHANGED_MODE) {
    return comInit;
  }

  IFilterMapper2* mapper = nullptr;
  HRESULT hr = CoCreateInstance(CLSID_FilterMapper2, nullptr, CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&mapper));
  if (SUCCEEDED(hr) && mapper != nullptr) {
    static const REGPINTYPES kPinTypes[] = {
        {&MEDIATYPE_Video, &MEDIASUBTYPE_YUY2},
        {&MEDIATYPE_Video, &MEDIASUBTYPE_NV12},
        {&MEDIATYPE_Video, &MEDIASUBTYPE_RGB24},
    };
    static const REGFILTERPINS2 kPinReg = {
        REG_PINFLAG_B_OUTPUT,
        1,
        3,
        kPinTypes,
        0,
        nullptr,
        &PIN_CATEGORY_CAPTURE,
    };

    REGFILTER2 rf2{};
    rf2.dwVersion = 2;
    rf2.dwMerit = MERIT_DO_NOT_USE;
    rf2.cPins2 = 1;
    rf2.rgPins2 = &kPinReg;

    hr = mapper->RegisterFilter(
        phonecam::dshow::CLSID_PhoneCamDirectShowCamera,
        phonecam::dshow::kDirectShowCameraFriendlyName,
        nullptr,
        &CLSID_VideoInputDeviceCategory,
        nullptr,
        &rf2);
    mapper->Release();
  }

  if (needUninit) CoUninitialize();
  return hr;
}

STDAPI DllUnregisterServer() {
  const HRESULT comInit = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  const bool needUninit = SUCCEEDED(comInit);

  HRESULT hr = S_OK;
  if (SUCCEEDED(comInit) || comInit == RPC_E_CHANGED_MODE) {
    IFilterMapper2* mapper = nullptr;
    HRESULT mapHr = CoCreateInstance(CLSID_FilterMapper2, nullptr, CLSCTX_INPROC_SERVER,
                                     IID_PPV_ARGS(&mapper));
    if (SUCCEEDED(mapHr) && mapper != nullptr) {
      mapHr = mapper->UnregisterFilter(
          &CLSID_VideoInputDeviceCategory,
          nullptr,
          phonecam::dshow::CLSID_PhoneCamDirectShowCamera);
      // Ignore "not found" so unregister is idempotent.
      if (FAILED(mapHr) && mapHr != HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)) {
        hr = mapHr;
      }
      mapper->Release();
    }
  }

  const std::wstring clsidKey =
      std::wstring(L"Software\\Classes\\CLSID\\") +
      phonecam::dshow::kClsidDirectShowCameraString;

  RegDeleteTreeW(HKEY_CURRENT_USER, clsidKey.c_str());
  const LSTATUS lmDel = RegDeleteTreeW(HKEY_LOCAL_MACHINE, clsidKey.c_str());
  if (lmDel != ERROR_SUCCESS && lmDel != ERROR_FILE_NOT_FOUND && SUCCEEDED(hr)) {
    hr = HRESULT_FROM_WIN32(lmDel);
  }

  if (needUninit) CoUninitialize();
  return hr;
}
