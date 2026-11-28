/**
 * PhoneCam Windows 10/11 User-Mode DirectShow Virtual Camera.
 *
 * Clean, zero-external-dependency C++17 DirectShow COM source filter
 * (no DirectShow BaseClasses dependency, no kernel driver, no mfsensorgroup.dll).
 *
 * Reads NV12 frames from the 68-byte packed seqlock shared memory buffer
 * (C:\ProgramData\PhoneCam\framebuffer-v2.bin) and delivers negotiated
 * YUY2, NV12, or RGB24 samples at 30/60 fps to any DirectShow consumer
 * (OBS Studio, Zoom, Discord, Chrome/WebRTC, Teams, Skype, VLC).
 */

#pragma once

#include <windows.h>
#include <dshow.h>
#include <strmif.h>
#include <uuids.h>
#include <amvideo.h>
#include <olectl.h>
#include <ks.h>
#include <ksmedia.h>

#include <atomic>
#include <cstdint>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "phonecam/frame_shm.hpp"

namespace phonecam::dshow {

// {C84A21E7-4F3B-4E91-9A2D-6D7E5C1B8A42}
// Distinct from the Windows 11 Media Foundation virtual camera CLSID.
extern const CLSID CLSID_PhoneCamDirectShowCamera;

inline constexpr const wchar_t* kClsidDirectShowCameraString =
    L"{C84A21E7-4F3B-4E91-9A2D-6D7E5C1B8A42}";
inline constexpr const wchar_t* kDirectShowCameraFriendlyName = L"PhoneCam Camera";
inline constexpr const wchar_t* kCapturePinId = L"Capture";

void AddRefModule();
void ReleaseModule();
bool CanUnloadNow();

enum class PixelFormat : uint32_t {
  kYuy2 = 0,
  kNv12 = 1,
  kRgb24 = 2,
};

struct VideoFormatDesc {
  PixelFormat format;
  uint32_t width;
  uint32_t height;
  uint32_t fps;
  REFERENCE_TIME avgTimePerFrame;  // 100 ns units (166667 = 60fps, 333333 = 30fps)
};

class PhoneCamDShowFilter;
class PhoneCamDShowPin;

/**
 * DirectShow IEnumPins implementation for PhoneCamDShowFilter.
 */
class PhoneCamEnumPins : public IEnumPins {
 public:
  explicit PhoneCamEnumPins(PhoneCamDShowPin* pin, size_t index = 0);
  virtual ~PhoneCamEnumPins();

  // IUnknown
  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
  STDMETHODIMP_(ULONG) AddRef() override;
  STDMETHODIMP_(ULONG) Release() override;

  // IEnumPins
  STDMETHODIMP Next(ULONG cPins, IPin** ppPins, ULONG* pcFetched) override;
  STDMETHODIMP Skip(ULONG cPins) override;
  STDMETHODIMP Reset() override;
  STDMETHODIMP Clone(IEnumPins** ppEnum) override;

 private:
  std::atomic<ULONG> refCount_{1};
  PhoneCamDShowPin* pin_{nullptr};
  size_t index_{0};
};

/**
 * DirectShow IEnumMediaTypes implementation for PhoneCamDShowPin.
 */
class PhoneCamEnumMediaTypes : public IEnumMediaTypes {
 public:
  explicit PhoneCamEnumMediaTypes(PhoneCamDShowPin* pin, size_t index = 0);
  virtual ~PhoneCamEnumMediaTypes();

  // IUnknown
  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
  STDMETHODIMP_(ULONG) AddRef() override;
  STDMETHODIMP_(ULONG) Release() override;

  // IEnumMediaTypes
  STDMETHODIMP Next(ULONG cMediaTypes, AM_MEDIA_TYPE** ppMediaTypes, ULONG* pcFetched) override;
  STDMETHODIMP Skip(ULONG cMediaTypes) override;
  STDMETHODIMP Reset() override;
  STDMETHODIMP Clone(IEnumMediaTypes** ppEnum) override;

 private:
  std::atomic<ULONG> refCount_{1};
  PhoneCamDShowPin* pin_{nullptr};
  size_t index_{0};
};

/**
 * DirectShow output capture pin implementing IPin, IAMStreamConfig,
 * IKsPropertySet (AMPROPSETID_Pin -> PIN_CATEGORY_CAPTURE), and IQualityControl.
 */
class PhoneCamDShowPin : public IPin,
                         public IAMStreamConfig,
                         public IKsPropertySet,
                         public IQualityControl {
 public:
  explicit PhoneCamDShowPin(PhoneCamDShowFilter* filter);
  virtual ~PhoneCamDShowPin();

  // IUnknown (delegated lifetime or independent with parent reference)
  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
  STDMETHODIMP_(ULONG) AddRef() override;
  STDMETHODIMP_(ULONG) Release() override;

  // IPin
  STDMETHODIMP Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) override;
  STDMETHODIMP ReceiveConnection(IPin* pConnector, const AM_MEDIA_TYPE* pmt) override;
  STDMETHODIMP Disconnect() override;
  STDMETHODIMP ConnectedTo(IPin** pPin) override;
  STDMETHODIMP ConnectionMediaType(AM_MEDIA_TYPE* pmt) override;
  STDMETHODIMP QueryPinInfo(PIN_INFO* pInfo) override;
  STDMETHODIMP QueryDirection(PIN_DIRECTION* pPinDir) override;
  STDMETHODIMP QueryId(LPWSTR* Id) override;
  STDMETHODIMP QueryAccept(const AM_MEDIA_TYPE* pmt) override;
  STDMETHODIMP EnumMediaTypes(IEnumMediaTypes** ppEnum) override;
  STDMETHODIMP QueryInternalConnections(IPin** apPin, ULONG* nPin) override;
  STDMETHODIMP EndOfStream() override;
  STDMETHODIMP BeginFlush() override;
  STDMETHODIMP EndFlush() override;
  STDMETHODIMP NewSegment(REFERENCE_TIME tStart, REFERENCE_TIME tStop, double dRate) override;

  // IAMStreamConfig
  STDMETHODIMP SetFormat(AM_MEDIA_TYPE* pmt) override;
  STDMETHODIMP GetFormat(AM_MEDIA_TYPE** ppmt) override;
  STDMETHODIMP GetNumberOfCapabilities(int* piCount, int* piSize) override;
  STDMETHODIMP GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) override;

  // IKsPropertySet
  STDMETHODIMP Set(REFGUID guidPropSet, DWORD dwPropID, LPVOID pInstanceData,
                   DWORD cbInstanceData, LPVOID pPropData, DWORD cbPropData) override;
  STDMETHODIMP Get(REFGUID guidPropSet, DWORD dwPropID, LPVOID pInstanceData,
                   DWORD cbInstanceData, LPVOID pPropData, DWORD cbPropData,
                   DWORD* pcbReturned) override;
  STDMETHODIMP QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) override;

  // IQualityControl
  STDMETHODIMP Notify(IBaseFilter* pSelf, Quality q) override;
  STDMETHODIMP SetSink(IQualityControl* piqc) override;

  // Internal lifecycle driven by PhoneCamDShowFilter
  HRESULT Active();
  HRESULT Inactive();
  void OnRun(REFERENCE_TIME tStart);
  void OnPause();

  // Format table helpers for enumerator
  size_t GetMediaTypeCount() const;
  HRESULT BuildMediaTypeByIndex(size_t index, AM_MEDIA_TYPE* outMt) const;

 private:
  HRESULT TryConnectWithFormat(IPin* pReceivePin, const VideoFormatDesc& desc, bool rgbTopDown);
  HRESULT NegotiateAllocator(IMemInputPin* memInput, const VideoFormatDesc& desc,
                             IMemAllocator** ppAlloc);
  bool MatchMediaType(const AM_MEDIA_TYPE* pmt, VideoFormatDesc* outDesc, bool* outRgbTopDown) const;
  void WorkerLoop();
  bool WaitPacing100ns(LONGLONG wait100ns);

  PhoneCamDShowFilter* filter_{nullptr};  // Parent owns lifetime via AddRef/Release delegation
  std::mutex mutex_;

  IPin* connectedPin_{nullptr};
  IMemInputPin* memInputPin_{nullptr};
  IMemAllocator* allocator_{nullptr};
  AM_MEDIA_TYPE connectedMt_{};
  bool hasConnectedMt_{false};

  VideoFormatDesc activeFormat_{};
  bool activeRgbTopDown_{false};
  bool formatExplicitlySet_{false};

  // Push worker thread & pacing handles
  std::thread workerThread_;
  std::atomic<bool> threadRunning_{false};
  std::atomic<bool> streamingActive_{false};
  HANDLE stopEvent_{nullptr};
  HANDLE paceTimer_{nullptr};
  REFERENCE_TIME runStartTime_{0};

  // Shared memory reader & reusable buffers (zero per-frame heap alloc after warmup)
  phonecam::shm::FrameReader frameReader_;
  bool shmOpened_{false};
  bool forceTestPattern_{false};
  std::vector<uint8_t> shmBuffer_;
  std::vector<uint8_t> scaledNv12_;
  std::vector<uint8_t> transformedNv12_;
  std::vector<uint8_t> lastLiveNv12_;
  uint32_t lastLiveWidth_{0};
  uint32_t lastLiveHeight_{0};
  bool lastLiveMirror_{false};
  uint32_t lastLiveRotation_{0};
  bool haveLastLive_{false};
  uint64_t lastLiveTickMs_{0};
  std::vector<uint8_t> fallbackNv12_;
};

/**
 * DirectShow video capture source filter implementing IBaseFilter and IAMFilterMiscFlags.
 */
class PhoneCamDShowFilter : public IBaseFilter,
                            public IAMFilterMiscFlags {
 public:
  PhoneCamDShowFilter();
  virtual ~PhoneCamDShowFilter();

  // IUnknown
  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
  STDMETHODIMP_(ULONG) AddRef() override;
  STDMETHODIMP_(ULONG) Release() override;

  // IPersist
  STDMETHODIMP GetClassID(CLSID* pClassID) override;

  // IMediaFilter
  STDMETHODIMP Stop() override;
  STDMETHODIMP Pause() override;
  STDMETHODIMP Run(REFERENCE_TIME tStart) override;
  STDMETHODIMP GetState(DWORD dwMilliSecsTimeout, FILTER_STATE* State) override;
  STDMETHODIMP SetSyncSource(IReferenceClock* pClock) override;
  STDMETHODIMP GetSyncSource(IReferenceClock** pClock) override;

  // IBaseFilter
  STDMETHODIMP EnumPins(IEnumPins** ppEnum) override;
  STDMETHODIMP FindPin(LPCWSTR Id, IPin** ppPin) override;
  STDMETHODIMP QueryFilterInfo(FILTER_INFO* pInfo) override;
  STDMETHODIMP JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR pName) override;
  STDMETHODIMP QueryVendorInfo(LPWSTR* pVendorInfo) override;

  // IAMFilterMiscFlags
  STDMETHODIMP_(ULONG) GetMiscFlags() override;

  // Helpers used by PhoneCamDShowPin
  FILTER_STATE CurrentState() const { return state_.load(std::memory_order_acquire); }
  IFilterGraph* FilterGraph() const { return graph_; }

 private:
  std::atomic<ULONG> refCount_{1};
  std::mutex stateMutex_;
  std::atomic<FILTER_STATE> state_{State_Stopped};
  IFilterGraph* graph_{nullptr};  // Non-owning per DirectShow specification
  IReferenceClock* clock_{nullptr};
  std::wstring filterName_{kDirectShowCameraFriendlyName};
  PhoneCamDShowPin* pin_{nullptr};
};

/**
 * Standard COM IClassFactory creating PhoneCamDShowFilter instances.
 */
class PhoneCamDShowClassFactory : public IClassFactory {
 public:
  PhoneCamDShowClassFactory();
  virtual ~PhoneCamDShowClassFactory();

  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
  STDMETHODIMP_(ULONG) AddRef() override;
  STDMETHODIMP_(ULONG) Release() override;

  STDMETHODIMP CreateInstance(IUnknown* pUnkOuter, REFIID riid, void** ppv) override;
  STDMETHODIMP LockServer(BOOL fLock) override;

 private:
  std::atomic<ULONG> refCount_{1};
};

}  // namespace phonecam::dshow
