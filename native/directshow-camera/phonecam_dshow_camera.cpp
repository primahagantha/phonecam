#include "phonecam_dshow_camera.hpp"

#include "phonecam/nv12.hpp"
#include "placeholder_generator.hpp"
#include "vcam_log.hpp"

#include <vfwmsgs.h>

#include <algorithm>
#include <array>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <new>

#ifndef CREATE_WAITABLE_TIMER_HIGH_RESOLUTION
#define CREATE_WAITABLE_TIMER_HIGH_RESOLUTION 0x00000002
#endif

namespace phonecam::dshow {

// {C84A21E7-4F3B-4E91-9A2D-6D7E5C1B8A42}
const CLSID CLSID_PhoneCamDirectShowCamera = {
    0xc84a21e7, 0x4f3b, 0x4e91, {0x9a, 0x2d, 0x6d, 0x7e, 0x5c, 0x1b, 0x8a, 0x42}};

namespace {

std::atomic<long> g_moduleRefCount{0};

constexpr REFERENCE_TIME kDuration60Fps = 166667;  // 10,000,000 / 60
constexpr REFERENCE_TIME kDuration30Fps = 333333;  // 10,000,000 / 30
constexpr uint64_t kFailSafeHoldMs = 3000;

// Supported output formats: YUY2, NV12, and RGB24 across 1080p, 720p, and 480p @ 60/30 fps.
// YUY2 is placed first for universal compatibility across legacy and modern DirectShow hosts;
// NV12 and RGB24 are immediately enumerable for OBS, Zoom, Discord, Chrome, Teams, and Skype.
constexpr std::array<VideoFormatDesc, 18> kSupportedFormats = {{
    {PixelFormat::kYuy2,  1920, 1080, 60, kDuration60Fps},
    {PixelFormat::kYuy2,  1920, 1080, 30, kDuration30Fps},
    {PixelFormat::kYuy2,  1280,  720, 60, kDuration60Fps},
    {PixelFormat::kYuy2,  1280,  720, 30, kDuration30Fps},
    {PixelFormat::kYuy2,   640,  480, 60, kDuration60Fps},
    {PixelFormat::kYuy2,   640,  480, 30, kDuration30Fps},

    {PixelFormat::kNv12,  1920, 1080, 60, kDuration60Fps},
    {PixelFormat::kNv12,  1920, 1080, 30, kDuration30Fps},
    {PixelFormat::kNv12,  1280,  720, 60, kDuration60Fps},
    {PixelFormat::kNv12,  1280,  720, 30, kDuration30Fps},
    {PixelFormat::kNv12,   640,  480, 60, kDuration60Fps},
    {PixelFormat::kNv12,   640,  480, 30, kDuration30Fps},

    {PixelFormat::kRgb24, 1920, 1080, 60, kDuration60Fps},
    {PixelFormat::kRgb24, 1920, 1080, 30, kDuration30Fps},
    {PixelFormat::kRgb24, 1280,  720, 60, kDuration60Fps},
    {PixelFormat::kRgb24, 1280,  720, 30, kDuration30Fps},
    {PixelFormat::kRgb24,  640,  480, 60, kDuration60Fps},
    {PixelFormat::kRgb24,  640,  480, 30, kDuration30Fps},
}};

uint32_t BytesForFormat(const VideoFormatDesc& desc) {
  const uint64_t w = desc.width;
  const uint64_t h = desc.height;
  switch (desc.format) {
    case PixelFormat::kYuy2:
      return static_cast<uint32_t>(w * h * 2ull);
    case PixelFormat::kNv12:
      return static_cast<uint32_t>(w * h * 3ull / 2ull);
    case PixelFormat::kRgb24: {
      const uint64_t stride = ((w * 3ull) + 3ull) & ~3ull;
      return static_cast<uint32_t>(stride * h);
    }
  }
  return 0;
}

const GUID& SubtypeForFormat(PixelFormat fmt) {
  switch (fmt) {
    case PixelFormat::kYuy2:
      return MEDIASUBTYPE_YUY2;
    case PixelFormat::kNv12:
      return MEDIASUBTYPE_NV12;
    case PixelFormat::kRgb24:
      return MEDIASUBTYPE_RGB24;
  }
  return MEDIASUBTYPE_YUY2;
}

bool SubtypeToFormat(const GUID& subtype, PixelFormat* outFmt) {
  if (subtype == MEDIASUBTYPE_YUY2) {
    *outFmt = PixelFormat::kYuy2;
    return true;
  }
  if (subtype == MEDIASUBTYPE_NV12) {
    *outFmt = PixelFormat::kNv12;
    return true;
  }
  if (subtype == MEDIASUBTYPE_RGB24) {
    *outFmt = PixelFormat::kRgb24;
    return true;
  }
  return false;
}

void FreeMediaTypeContents(AM_MEDIA_TYPE& mt) {
  if (mt.cbFormat != 0 && mt.pbFormat != nullptr) {
    CoTaskMemFree(mt.pbFormat);
    mt.cbFormat = 0;
    mt.pbFormat = nullptr;
  }
  if (mt.pUnk != nullptr) {
    mt.pUnk->Release();
    mt.pUnk = nullptr;
  }
}

void DeleteMediaType(AM_MEDIA_TYPE* pmt) {
  if (pmt != nullptr) {
    FreeMediaTypeContents(*pmt);
    CoTaskMemFree(pmt);
  }
}

HRESULT CopyMediaType(AM_MEDIA_TYPE* dst, const AM_MEDIA_TYPE* src) {
  if (!dst || !src) return E_POINTER;
  *dst = *src;
  dst->pbFormat = nullptr;
  dst->pUnk = nullptr;
  if (src->cbFormat > 0 && src->pbFormat != nullptr) {
    dst->pbFormat = static_cast<BYTE*>(CoTaskMemAlloc(src->cbFormat));
    if (!dst->pbFormat) {
      dst->cbFormat = 0;
      return E_OUTOFMEMORY;
    }
    std::memcpy(dst->pbFormat, src->pbFormat, src->cbFormat);
  } else {
    dst->cbFormat = 0;
  }
  if (src->pUnk != nullptr) {
    dst->pUnk = src->pUnk;
    dst->pUnk->AddRef();
  }
  return S_OK;
}

HRESULT FillMediaType(const VideoFormatDesc& desc, bool rgbTopDown, AM_MEDIA_TYPE* outMt) {
  if (!outMt) return E_POINTER;
  std::memset(outMt, 0, sizeof(AM_MEDIA_TYPE));

  auto* vih = static_cast<VIDEOINFOHEADER*>(CoTaskMemAlloc(sizeof(VIDEOINFOHEADER)));
  if (!vih) return E_OUTOFMEMORY;
  std::memset(vih, 0, sizeof(VIDEOINFOHEADER));

  const uint32_t sampleSize = BytesForFormat(desc);
  const uint64_t bitRate =
      std::min<uint64_t>(static_cast<uint64_t>(sampleSize) * 8ull * desc.fps, 0xFFFFFFFFull);

  vih->rcSource = {0, 0, static_cast<LONG>(desc.width), static_cast<LONG>(desc.height)};
  vih->rcTarget = {0, 0, static_cast<LONG>(desc.width), static_cast<LONG>(desc.height)};
  vih->dwBitRate = static_cast<DWORD>(bitRate);
  vih->dwBitErrorRate = 0;
  vih->AvgTimePerFrame = desc.avgTimePerFrame;

  vih->bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
  vih->bmiHeader.biWidth = static_cast<LONG>(desc.width);
  vih->bmiHeader.biHeight =
      (desc.format == PixelFormat::kRgb24 && rgbTopDown)
          ? -static_cast<LONG>(desc.height)
          : static_cast<LONG>(desc.height);
  vih->bmiHeader.biPlanes = 1;
  vih->bmiHeader.biSizeImage = sampleSize;

  switch (desc.format) {
    case PixelFormat::kYuy2:
      vih->bmiHeader.biBitCount = 16;
      vih->bmiHeader.biCompression = MAKEFOURCC('Y', 'U', 'Y', '2');
      break;
    case PixelFormat::kNv12:
      vih->bmiHeader.biBitCount = 12;
      vih->bmiHeader.biCompression = MAKEFOURCC('N', 'V', '1', '2');
      break;
    case PixelFormat::kRgb24:
      vih->bmiHeader.biBitCount = 24;
      vih->bmiHeader.biCompression = BI_RGB;
      break;
  }

  outMt->majortype = MEDIATYPE_Video;
  outMt->subtype = SubtypeForFormat(desc.format);
  outMt->bFixedSizeSamples = TRUE;
  outMt->bTemporalCompression = FALSE;
  outMt->lSampleSize = sampleSize;
  outMt->formattype = FORMAT_VideoInfo;
  outMt->pUnk = nullptr;
  outMt->cbFormat = sizeof(VIDEOINFOHEADER);
  outMt->pbFormat = reinterpret_cast<BYTE*>(vih);
  return S_OK;
}

inline uint8_t ClampByte(int v) {
  return static_cast<uint8_t>(v < 0 ? 0 : (v > 255 ? 255 : v));
}

void ConvertNv12ToYuy2(const uint8_t* nv12, uint32_t width, uint32_t height, uint8_t* dst) {
  const uint8_t* yPlane = nv12;
  const uint8_t* uvPlane = nv12 + static_cast<size_t>(width) * height;
  const size_t dstStride = static_cast<size_t>(width) * 2;

  for (uint32_t y = 0; y < height; ++y) {
    const uint8_t* yRow = yPlane + static_cast<size_t>(y) * width;
    const uint8_t* uvRow = uvPlane + static_cast<size_t>(y / 2) * width;
    uint8_t* outRow = dst + static_cast<size_t>(y) * dstStride;
    for (uint32_t x = 0; x + 1 < width; x += 2) {
      outRow[x * 2 + 0] = yRow[x];
      outRow[x * 2 + 1] = uvRow[x];      // U
      outRow[x * 2 + 2] = yRow[x + 1];
      outRow[x * 2 + 3] = uvRow[x + 1];  // V
    }
  }
}

void ConvertNv12ToRgb24(const uint8_t* nv12, uint32_t width, uint32_t height,
                        bool topDown, uint8_t* dst) {
  const uint8_t* yPlane = nv12;
  const uint8_t* uvPlane = nv12 + static_cast<size_t>(width) * height;
  const size_t dstStride = ((static_cast<size_t>(width) * 3) + 3) & ~static_cast<size_t>(3);

  for (uint32_t y = 0; y < height; ++y) {
    const uint8_t* yRow = yPlane + static_cast<size_t>(y) * width;
    const uint8_t* uvRow = uvPlane + static_cast<size_t>(y / 2) * width;
    const uint32_t dstY = topDown ? y : (height - 1u - y);
    uint8_t* outRow = dst + static_cast<size_t>(dstY) * dstStride;

    for (uint32_t x = 0; x < width; ++x) {
      const uint32_t uvIdx = x & ~1u;
      const int c = static_cast<int>(yRow[x]) - 16;
      const int d = static_cast<int>(uvRow[uvIdx]) - 128;
      const int e = static_cast<int>(uvRow[uvIdx + 1u]) - 128;

      // Rec.709 limited-range YUV -> RGB, packed as Windows DIB BGR24.
      const int yScaled = 298 * c + 128;
      const int r = (yScaled + 459 * e) >> 8;
      const int g = (yScaled - 55 * d - 136 * e) >> 8;
      const int b = (yScaled + 541 * d) >> 8;

      const size_t off = static_cast<size_t>(x) * 3;
      outRow[off + 0] = ClampByte(b);
      outRow[off + 1] = ClampByte(g);
      outRow[off + 2] = ClampByte(r);
    }
  }
}

void FillSolidBlackNv12(uint32_t width, uint32_t height, std::vector<uint8_t>* out) {
  const size_t yBytes = static_cast<size_t>(width) * height;
  const size_t uvBytes = yBytes / 2;
  out->resize(yBytes + uvBytes);
  std::memset(out->data(), 16, yBytes);
  std::memset(out->data() + yBytes, 128, uvBytes);
}

LONGLONG Now100ns() {
  static const LARGE_INTEGER kFreq = []() {
    LARGE_INTEGER f{};
    QueryPerformanceFrequency(&f);
    return f;
  }();
  LARGE_INTEGER counter{};
  QueryPerformanceCounter(&counter);
  if (kFreq.QuadPart <= 0) return 0;
  // Split quotient + remainder to prevent 64-bit multiplication overflow on long uptimes.
  const LONGLONG secs = counter.QuadPart / kFreq.QuadPart;
  const LONGLONG rem = counter.QuadPart % kFreq.QuadPart;
  return secs * 10000000LL + (rem * 10000000LL) / kFreq.QuadPart;
}

}  // namespace

void AddRefModule() { g_moduleRefCount.fetch_add(1, std::memory_order_relaxed); }
void ReleaseModule() { g_moduleRefCount.fetch_sub(1, std::memory_order_relaxed); }
bool CanUnloadNow() { return g_moduleRefCount.load(std::memory_order_acquire) == 0; }

// ============================================================================
// PhoneCamEnumPins
// ============================================================================

PhoneCamEnumPins::PhoneCamEnumPins(PhoneCamDShowPin* pin, size_t index)
    : pin_(pin), index_(index) {
  AddRefModule();
  if (pin_) pin_->AddRef();
}

PhoneCamEnumPins::~PhoneCamEnumPins() {
  if (pin_) {
    pin_->Release();
    pin_ = nullptr;
  }
  ReleaseModule();
}

STDMETHODIMP PhoneCamEnumPins::QueryInterface(REFIID riid, void** ppv) {
  if (!ppv) return E_POINTER;
  *ppv = nullptr;
  if (riid == IID_IUnknown || riid == IID_IEnumPins) {
    *ppv = static_cast<IEnumPins*>(this);
    AddRef();
    return S_OK;
  }
  return E_NOINTERFACE;
}

STDMETHODIMP_(ULONG) PhoneCamEnumPins::AddRef() {
  return refCount_.fetch_add(1, std::memory_order_relaxed) + 1;
}

STDMETHODIMP_(ULONG) PhoneCamEnumPins::Release() {
  const ULONG count = refCount_.fetch_sub(1, std::memory_order_acq_rel) - 1;
  if (count == 0) delete this;
  return count;
}

STDMETHODIMP PhoneCamEnumPins::Next(ULONG cPins, IPin** ppPins, ULONG* pcFetched) {
  if (!ppPins) return E_POINTER;
  if (cPins > 1 && !pcFetched) return E_INVALIDARG;

  ULONG fetched = 0;
  if (cPins > 0 && index_ == 0 && pin_ != nullptr) {
    ppPins[0] = static_cast<IPin*>(pin_);
    pin_->AddRef();
    index_ = 1;
    fetched = 1;
  }
  if (pcFetched) *pcFetched = fetched;
  return (fetched == cPins) ? S_OK : S_FALSE;
}

STDMETHODIMP PhoneCamEnumPins::Skip(ULONG cPins) {
  const size_t remaining = (index_ < 1) ? (1 - index_) : 0;
  if (cPins > remaining) {
    index_ = 1;
    return S_FALSE;
  }
  index_ += cPins;
  return S_OK;
}

STDMETHODIMP PhoneCamEnumPins::Reset() {
  index_ = 0;
  return S_OK;
}

STDMETHODIMP PhoneCamEnumPins::Clone(IEnumPins** ppEnum) {
  if (!ppEnum) return E_POINTER;
  *ppEnum = new (std::nothrow) PhoneCamEnumPins(pin_, index_);
  return (*ppEnum != nullptr) ? S_OK : E_OUTOFMEMORY;
}

// ============================================================================
// PhoneCamEnumMediaTypes
// ============================================================================

PhoneCamEnumMediaTypes::PhoneCamEnumMediaTypes(PhoneCamDShowPin* pin, size_t index)
    : pin_(pin), index_(index) {
  AddRefModule();
  if (pin_) pin_->AddRef();
}

PhoneCamEnumMediaTypes::~PhoneCamEnumMediaTypes() {
  if (pin_) {
    pin_->Release();
    pin_ = nullptr;
  }
  ReleaseModule();
}

STDMETHODIMP PhoneCamEnumMediaTypes::QueryInterface(REFIID riid, void** ppv) {
  if (!ppv) return E_POINTER;
  *ppv = nullptr;
  if (riid == IID_IUnknown || riid == IID_IEnumMediaTypes) {
    *ppv = static_cast<IEnumMediaTypes*>(this);
    AddRef();
    return S_OK;
  }
  return E_NOINTERFACE;
}

STDMETHODIMP_(ULONG) PhoneCamEnumMediaTypes::AddRef() {
  return refCount_.fetch_add(1, std::memory_order_relaxed) + 1;
}

STDMETHODIMP_(ULONG) PhoneCamEnumMediaTypes::Release() {
  const ULONG count = refCount_.fetch_sub(1, std::memory_order_acq_rel) - 1;
  if (count == 0) delete this;
  return count;
}

STDMETHODIMP PhoneCamEnumMediaTypes::Next(ULONG cMediaTypes, AM_MEDIA_TYPE** ppMediaTypes,
                                          ULONG* pcFetched) {
  if (!ppMediaTypes) return E_POINTER;
  if (cMediaTypes > 1 && !pcFetched) return E_INVALIDARG;

  ULONG fetched = 0;
  const size_t total = pin_ ? pin_->GetMediaTypeCount() : 0;
  while (fetched < cMediaTypes && index_ < total) {
    auto* pmt = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE)));
    if (!pmt) {
      for (ULONG i = 0; i < fetched; ++i) DeleteMediaType(ppMediaTypes[i]);
      if (pcFetched) *pcFetched = 0;
      return E_OUTOFMEMORY;
    }
    const HRESULT hr = pin_->BuildMediaTypeByIndex(index_, pmt);
    if (FAILED(hr)) {
      CoTaskMemFree(pmt);
      for (ULONG i = 0; i < fetched; ++i) DeleteMediaType(ppMediaTypes[i]);
      if (pcFetched) *pcFetched = 0;
      return hr;
    }
    ppMediaTypes[fetched++] = pmt;
    ++index_;
  }
  if (pcFetched) *pcFetched = fetched;
  return (fetched == cMediaTypes) ? S_OK : S_FALSE;
}

STDMETHODIMP PhoneCamEnumMediaTypes::Skip(ULONG cMediaTypes) {
  const size_t total = pin_ ? pin_->GetMediaTypeCount() : 0;
  if (index_ + cMediaTypes > total) {
    index_ = total;
    return S_FALSE;
  }
  index_ += cMediaTypes;
  return S_OK;
}

STDMETHODIMP PhoneCamEnumMediaTypes::Reset() {
  index_ = 0;
  return S_OK;
}

STDMETHODIMP PhoneCamEnumMediaTypes::Clone(IEnumMediaTypes** ppEnum) {
  if (!ppEnum) return E_POINTER;
  *ppEnum = new (std::nothrow) PhoneCamEnumMediaTypes(pin_, index_);
  return (*ppEnum != nullptr) ? S_OK : E_OUTOFMEMORY;
}

// ============================================================================
// PhoneCamDShowPin
// ============================================================================

PhoneCamDShowPin::PhoneCamDShowPin(PhoneCamDShowFilter* filter)
    : filter_(filter), activeFormat_(kSupportedFormats[0]) {
  stopEvent_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);

  // High-resolution waitable timer with automatic Win10 < 1803 fallback.
  paceTimer_ = CreateWaitableTimerExW(
      nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
  if (!paceTimer_) {
    paceTimer_ = CreateWaitableTimerW(nullptr, FALSE, nullptr);
  }

  wchar_t envBuf[16] = {0};
  if (GetEnvironmentVariableW(L"PHONECAM_VCAM_TEST_PATTERN", envBuf, 16) > 0) {
    forceTestPattern_ = (envBuf[0] == L'1');
  }
}

PhoneCamDShowPin::~PhoneCamDShowPin() {
  Inactive();
  if (connectedPin_) {
    connectedPin_->Release();
    connectedPin_ = nullptr;
  }
  if (memInputPin_) {
    memInputPin_->Release();
    memInputPin_ = nullptr;
  }
  if (allocator_) {
    allocator_->Release();
    allocator_ = nullptr;
  }
  if (hasConnectedMt_) {
    FreeMediaTypeContents(connectedMt_);
    hasConnectedMt_ = false;
  }
  if (paceTimer_) {
    CloseHandle(paceTimer_);
    paceTimer_ = nullptr;
  }
  if (stopEvent_) {
    CloseHandle(stopEvent_);
    stopEvent_ = nullptr;
  }
}

STDMETHODIMP PhoneCamDShowPin::QueryInterface(REFIID riid, void** ppv) {
  if (!ppv) return E_POINTER;
  *ppv = nullptr;
  if (riid == IID_IUnknown || riid == IID_IPin) {
    *ppv = static_cast<IPin*>(this);
  } else if (riid == IID_IAMStreamConfig) {
    *ppv = static_cast<IAMStreamConfig*>(this);
  } else if (riid == IID_IKsPropertySet) {
    *ppv = static_cast<IKsPropertySet*>(this);
  } else if (riid == IID_IQualityControl) {
    *ppv = static_cast<IQualityControl*>(this);
  } else {
    return E_NOINTERFACE;
  }
  AddRef();
  return S_OK;
}

STDMETHODIMP_(ULONG) PhoneCamDShowPin::AddRef() {
  return filter_->AddRef();
}

STDMETHODIMP_(ULONG) PhoneCamDShowPin::Release() {
  return filter_->Release();
}

size_t PhoneCamDShowPin::GetMediaTypeCount() const {
  return kSupportedFormats.size();
}

HRESULT PhoneCamDShowPin::BuildMediaTypeByIndex(size_t index, AM_MEDIA_TYPE* outMt) const {
  if (!outMt) return E_POINTER;
  if (index >= kSupportedFormats.size()) return VFW_S_NO_MORE_ITEMS;
  // When IAMStreamConfig::SetFormat was explicitly called, expose the chosen
  // format first so graph negotiation picks it naturally.
  if (formatExplicitlySet_) {
    if (index == 0) {
      return FillMediaType(activeFormat_, activeRgbTopDown_, outMt);
    }
    size_t cursor = 1;
    for (const auto& fmt : kSupportedFormats) {
      if (fmt.format == activeFormat_.format &&
          fmt.width == activeFormat_.width &&
          fmt.height == activeFormat_.height &&
          fmt.fps == activeFormat_.fps) {
        continue;
      }
      if (cursor == index) {
        return FillMediaType(fmt, false, outMt);
      }
      ++cursor;
    }
  }
  return FillMediaType(kSupportedFormats[index], false, outMt);
}

bool PhoneCamDShowPin::MatchMediaType(const AM_MEDIA_TYPE* pmt,
                                      VideoFormatDesc* outDesc,
                                      bool* outRgbTopDown) const {
  if (!pmt) return false;
  if (pmt->majortype != GUID_NULL && pmt->majortype != MEDIATYPE_Video) {
    return false;
  }

  const bool hasSubtype = (pmt->subtype != GUID_NULL);
  PixelFormat reqFormat = activeFormat_.format;
  if (hasSubtype && !SubtypeToFormat(pmt->subtype, &reqFormat)) {
    return false;
  }

  bool hasDimensions = false;
  uint32_t reqW = 0;
  uint32_t reqH = 0;
  REFERENCE_TIME reqInterval = 0;
  bool rgbTopDown = false;

  if (pmt->formattype != GUID_NULL) {
    if (pmt->formattype != FORMAT_VideoInfo) return false;
    if (pmt->cbFormat < sizeof(VIDEOINFOHEADER) || pmt->pbFormat == nullptr) return false;
    const auto* vih = reinterpret_cast<const VIDEOINFOHEADER*>(pmt->pbFormat);
    if (vih->bmiHeader.biWidth > 0 && vih->bmiHeader.biHeight != 0) {
      hasDimensions = true;
      reqW = static_cast<uint32_t>(vih->bmiHeader.biWidth);
      reqH = static_cast<uint32_t>(
          vih->bmiHeader.biHeight < 0 ? -vih->bmiHeader.biHeight : vih->bmiHeader.biHeight);
      rgbTopDown = (vih->bmiHeader.biHeight < 0);
    }
    reqInterval = vih->AvgTimePerFrame;
  }

  for (const auto& candidate : kSupportedFormats) {
    if (hasSubtype && candidate.format != reqFormat) continue;
    if (hasDimensions && (candidate.width != reqW || candidate.height != reqH)) continue;
    if (reqInterval > 0) {
      // Allow +-5% tolerance around 60 fps (166667) or 30 fps (333333).
      const REFERENCE_TIME diff = (reqInterval > candidate.avgTimePerFrame)
                                      ? (reqInterval - candidate.avgTimePerFrame)
                                      : (candidate.avgTimePerFrame - reqInterval);
      if (diff > (candidate.avgTimePerFrame / 20 + 1000)) continue;
    }
    if (outDesc) *outDesc = candidate;
    if (outRgbTopDown) *outRgbTopDown = (candidate.format == PixelFormat::kRgb24) && rgbTopDown;
    return true;
  }
  return false;
}

HRESULT PhoneCamDShowPin::NegotiateAllocator(IMemInputPin* memInput,
                                             const VideoFormatDesc& desc,
                                             IMemAllocator** ppAlloc) {
  if (!memInput || !ppAlloc) return E_POINTER;
  *ppAlloc = nullptr;

  ALLOCATOR_PROPERTIES propReq{};
  memInput->GetAllocatorRequirements(&propReq);

  const long neededBytes = static_cast<long>(BytesForFormat(desc));
  ALLOCATOR_PROPERTIES propWant{};
  propWant.cBuffers = std::max<long>(propReq.cBuffers, 2);
  propWant.cbBuffer = std::max<long>(propReq.cbBuffer, neededBytes);
  propWant.cbAlign = std::max<long>(propReq.cbAlign, 1);
  propWant.cbPrefix = propReq.cbPrefix;

  IMemAllocator* alloc = nullptr;
  HRESULT hr = memInput->GetAllocator(&alloc);
  if (FAILED(hr) || alloc == nullptr) {
    hr = CoCreateInstance(CLSID_MemoryAllocator, nullptr, CLSCTX_INPROC_SERVER,
                          IID_PPV_ARGS(&alloc));
    if (FAILED(hr) || alloc == nullptr) return hr;
  }

  ALLOCATOR_PROPERTIES propActual{};
  hr = alloc->SetProperties(&propWant, &propActual);
  if (FAILED(hr)) {
    alloc->Release();
    return hr;
  }
  if (propActual.cbBuffer < neededBytes || propActual.cBuffers < 1) {
    alloc->Release();
    return VFW_E_BUFFERS_OUTSTANDING;
  }

  hr = memInput->NotifyAllocator(alloc, FALSE);
  if (FAILED(hr)) {
    alloc->Release();
    return hr;
  }

  *ppAlloc = alloc;
  return S_OK;
}

HRESULT PhoneCamDShowPin::TryConnectWithFormat(IPin* pReceivePin,
                                               const VideoFormatDesc& desc,
                                               bool rgbTopDown) {
  AM_MEDIA_TYPE mt{};
  HRESULT hr = FillMediaType(desc, rgbTopDown, &mt);
  if (FAILED(hr)) return hr;

  IMemInputPin* memInput = nullptr;
  hr = pReceivePin->QueryInterface(IID_PPV_ARGS(&memInput));
  if (FAILED(hr) || !memInput) {
    FreeMediaTypeContents(mt);
    return VFW_E_NO_TRANSPORT;
  }

  hr = pReceivePin->ReceiveConnection(static_cast<IPin*>(this), &mt);
  if (FAILED(hr)) {
    memInput->Release();
    FreeMediaTypeContents(mt);
    return hr;
  }

  IMemAllocator* alloc = nullptr;
  hr = NegotiateAllocator(memInput, desc, &alloc);
  if (FAILED(hr)) {
    pReceivePin->Disconnect();
    memInput->Release();
    FreeMediaTypeContents(mt);
    return hr;
  }

  connectedPin_ = pReceivePin;
  connectedPin_->AddRef();
  memInputPin_ = memInput;
  allocator_ = alloc;
  connectedMt_ = mt;
  hasConnectedMt_ = true;
  activeFormat_ = desc;
  activeRgbTopDown_ = rgbTopDown;
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) {
  if (!pReceivePin) return E_POINTER;
  std::lock_guard<std::mutex> lock(mutex_);
  if (filter_->CurrentState() != State_Stopped) return VFW_E_NOT_STOPPED;
  if (connectedPin_ != nullptr) return VFW_E_ALREADY_CONNECTED;

  PIN_DIRECTION dir = PINDIR_OUTPUT;
  if (FAILED(pReceivePin->QueryDirection(&dir)) || dir != PINDIR_INPUT) {
    return VFW_E_INVALID_DIRECTION;
  }

  if (pmt != nullptr) {
    VideoFormatDesc matched{};
    bool rgbTopDown = false;
    if (!MatchMediaType(pmt, &matched, &rgbTopDown)) {
      return VFW_E_TYPE_NOT_ACCEPTED;
    }
    return TryConnectWithFormat(pReceivePin, matched, rgbTopDown);
  }

  // Try the active/preferred format first.
  HRESULT hr = TryConnectWithFormat(pReceivePin, activeFormat_, activeRgbTopDown_);
  if (SUCCEEDED(hr)) return S_OK;

  // Fall back to enumerating all supported formats (YUY2 -> NV12 -> RGB24).
  for (const auto& fmt : kSupportedFormats) {
    if (fmt.format == activeFormat_.format &&
        fmt.width == activeFormat_.width &&
        fmt.height == activeFormat_.height &&
        fmt.fps == activeFormat_.fps) {
      continue;
    }
    hr = TryConnectWithFormat(pReceivePin, fmt, false);
    if (SUCCEEDED(hr)) return S_OK;
  }

  return VFW_E_NO_ACCEPTABLE_TYPES;
}

STDMETHODIMP PhoneCamDShowPin::ReceiveConnection(IPin* pConnector, const AM_MEDIA_TYPE* pmt) {
  (void)pConnector;
  (void)pmt;
  return E_UNEXPECTED;
}

STDMETHODIMP PhoneCamDShowPin::Disconnect() {
  std::lock_guard<std::mutex> lock(mutex_);
  if (filter_->CurrentState() != State_Stopped) return VFW_E_NOT_STOPPED;
  if (!connectedPin_) return S_FALSE;

  connectedPin_->Release();
  connectedPin_ = nullptr;
  if (memInputPin_) {
    memInputPin_->Release();
    memInputPin_ = nullptr;
  }
  if (allocator_) {
    allocator_->Release();
    allocator_ = nullptr;
  }
  if (hasConnectedMt_) {
    FreeMediaTypeContents(connectedMt_);
    hasConnectedMt_ = false;
  }
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::ConnectedTo(IPin** pPin) {
  if (!pPin) return E_POINTER;
  *pPin = nullptr;
  std::lock_guard<std::mutex> lock(mutex_);
  if (!connectedPin_) return VFW_E_NOT_CONNECTED;
  *pPin = connectedPin_;
  (*pPin)->AddRef();
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::ConnectionMediaType(AM_MEDIA_TYPE* pmt) {
  if (!pmt) return E_POINTER;
  std::lock_guard<std::mutex> lock(mutex_);
  if (!connectedPin_ || !hasConnectedMt_) return VFW_E_NOT_CONNECTED;
  return CopyMediaType(pmt, &connectedMt_);
}

STDMETHODIMP PhoneCamDShowPin::QueryPinInfo(PIN_INFO* pInfo) {
  if (!pInfo) return E_POINTER;
  pInfo->pFilter = static_cast<IBaseFilter*>(filter_);
  filter_->AddRef();
  pInfo->dir = PINDIR_OUTPUT;
  wcsncpy_s(pInfo->achName, MAX_PIN_NAME, kCapturePinId, _TRUNCATE);
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::QueryDirection(PIN_DIRECTION* pPinDir) {
  if (!pPinDir) return E_POINTER;
  *pPinDir = PINDIR_OUTPUT;
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::QueryId(LPWSTR* Id) {
  if (!Id) return E_POINTER;
  const size_t chars = wcslen(kCapturePinId) + 1;
  auto* copy = static_cast<LPWSTR>(CoTaskMemAlloc(chars * sizeof(wchar_t)));
  if (!copy) return E_OUTOFMEMORY;
  std::memcpy(copy, kCapturePinId, chars * sizeof(wchar_t));
  *Id = copy;
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::QueryAccept(const AM_MEDIA_TYPE* pmt) {
  if (!pmt) return E_POINTER;
  return MatchMediaType(pmt, nullptr, nullptr) ? S_OK : S_FALSE;
}

STDMETHODIMP PhoneCamDShowPin::EnumMediaTypes(IEnumMediaTypes** ppEnum) {
  if (!ppEnum) return E_POINTER;
  *ppEnum = new (std::nothrow) PhoneCamEnumMediaTypes(this, 0);
  return (*ppEnum != nullptr) ? S_OK : E_OUTOFMEMORY;
}

STDMETHODIMP PhoneCamDShowPin::QueryInternalConnections(IPin** apPin, ULONG* nPin) {
  (void)apPin;
  (void)nPin;
  return E_NOTIMPL;
}

STDMETHODIMP PhoneCamDShowPin::EndOfStream() { return E_UNEXPECTED; }
STDMETHODIMP PhoneCamDShowPin::BeginFlush() { return E_UNEXPECTED; }
STDMETHODIMP PhoneCamDShowPin::EndFlush() { return E_UNEXPECTED; }
STDMETHODIMP PhoneCamDShowPin::NewSegment(REFERENCE_TIME, REFERENCE_TIME, double) {
  return S_OK;
}

// ---- IAMStreamConfig ----

STDMETHODIMP PhoneCamDShowPin::SetFormat(AM_MEDIA_TYPE* pmt) {
  IFilterGraph* graphToReconnect = nullptr;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    if (filter_->CurrentState() != State_Stopped) return VFW_E_NOT_STOPPED;

    if (pmt == nullptr) {
      activeFormat_ = kSupportedFormats[0];
      activeRgbTopDown_ = false;
      formatExplicitlySet_ = false;
      return S_OK;
    }

    VideoFormatDesc matched{};
    bool rgbTopDown = false;
    if (!MatchMediaType(pmt, &matched, &rgbTopDown)) {
      return VFW_E_INVALIDMEDIATYPE;
    }

    if (connectedPin_ != nullptr) {
      AM_MEDIA_TYPE newMt{};
      HRESULT hr = FillMediaType(matched, rgbTopDown, &newMt);
      if (FAILED(hr)) return hr;
      const HRESULT acceptHr = connectedPin_->QueryAccept(&newMt);
      FreeMediaTypeContents(newMt);
      if (acceptHr != S_OK) {
        return VFW_E_INVALIDMEDIATYPE;
      }
      graphToReconnect = filter_->FilterGraph();
      if (graphToReconnect != nullptr) {
        graphToReconnect->AddRef();
      }
    }

    activeFormat_ = matched;
    activeRgbTopDown_ = rgbTopDown;
    formatExplicitlySet_ = true;
  }

  if (graphToReconnect != nullptr) {
    // Reconnect outside mutex_ so Disconnect()/Connect() can renegotiate the
    // downstream allocator buffer size cleanly without deadlocking.
    const HRESULT hr = graphToReconnect->Reconnect(static_cast<IPin*>(this));
    graphToReconnect->Release();
    return hr;
  }

  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::GetFormat(AM_MEDIA_TYPE** ppmt) {
  if (!ppmt) return E_POINTER;
  *ppmt = nullptr;
  std::lock_guard<std::mutex> lock(mutex_);

  auto* pmt = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE)));
  if (!pmt) return E_OUTOFMEMORY;

  const HRESULT hr = FillMediaType(activeFormat_, activeRgbTopDown_, pmt);
  if (FAILED(hr)) {
    CoTaskMemFree(pmt);
    return hr;
  }
  *ppmt = pmt;
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::GetNumberOfCapabilities(int* piCount, int* piSize) {
  if (!piCount || !piSize) return E_POINTER;
  *piCount = static_cast<int>(kSupportedFormats.size());
  *piSize = static_cast<int>(sizeof(VIDEO_STREAM_CONFIG_CAPS));
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) {
  if (!ppmt || !pSCC) return E_POINTER;
  *ppmt = nullptr;
  if (iIndex < 0 || static_cast<size_t>(iIndex) >= kSupportedFormats.size()) {
    return S_FALSE;
  }

  const VideoFormatDesc& desc = kSupportedFormats[static_cast<size_t>(iIndex)];
  auto* pmt = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE)));
  if (!pmt) return E_OUTOFMEMORY;

  const HRESULT hr = FillMediaType(desc, false, pmt);
  if (FAILED(hr)) {
    CoTaskMemFree(pmt);
    return hr;
  }

  auto* caps = reinterpret_cast<VIDEO_STREAM_CONFIG_CAPS*>(pSCC);
  std::memset(caps, 0, sizeof(VIDEO_STREAM_CONFIG_CAPS));
  caps->guid = FORMAT_VideoInfo;
  caps->VideoStandard = 0;
  caps->InputSize = {static_cast<LONG>(desc.width), static_cast<LONG>(desc.height)};
  caps->MinCroppingSize = caps->InputSize;
  caps->MaxCroppingSize = caps->InputSize;
  caps->CropGranularityX = 1;
  caps->CropGranularityY = 1;
  caps->CropAlignX = 1;
  caps->CropAlignY = 1;
  caps->MinOutputSize = caps->InputSize;
  caps->MaxOutputSize = caps->InputSize;
  caps->OutputGranularityX = 1;
  caps->OutputGranularityY = 1;
  caps->StretchTapsX = 0;
  caps->StretchTapsY = 0;
  caps->ShrinkTapsX = 0;
  caps->ShrinkTapsY = 0;
  caps->MinFrameInterval = desc.avgTimePerFrame;
  caps->MaxFrameInterval = desc.avgTimePerFrame;
  const LONG bitRate = static_cast<LONG>(
      std::min<uint64_t>(static_cast<uint64_t>(BytesForFormat(desc)) * 8ull * desc.fps,
                         0x7FFFFFFFull));
  caps->MinBitsPerSecond = bitRate;
  caps->MaxBitsPerSecond = bitRate;

  *ppmt = pmt;
  return S_OK;
}

// ---- IKsPropertySet ----

STDMETHODIMP PhoneCamDShowPin::Set(REFGUID, DWORD, LPVOID, DWORD, LPVOID, DWORD) {
  return E_NOTIMPL;
}

STDMETHODIMP PhoneCamDShowPin::Get(REFGUID guidPropSet, DWORD dwPropID,
                                   LPVOID pInstanceData, DWORD cbInstanceData,
                                   LPVOID pPropData, DWORD cbPropData,
                                   DWORD* pcbReturned) {
  (void)pInstanceData;
  (void)cbInstanceData;
  if (guidPropSet != AMPROPSETID_Pin) return E_PROP_SET_UNSUPPORTED;
  if (dwPropID != AMPROPERTY_PIN_CATEGORY) return E_PROP_ID_UNSUPPORTED;

  if (pcbReturned) *pcbReturned = sizeof(GUID);
  if (!pPropData) return S_OK;
  if (cbPropData < sizeof(GUID)) return E_UNEXPECTED;

  *static_cast<GUID*>(pPropData) = PIN_CATEGORY_CAPTURE;
  return S_OK;
}

STDMETHODIMP PhoneCamDShowPin::QuerySupported(REFGUID guidPropSet, DWORD dwPropID,
                                              DWORD* pTypeSupport) {
  if (guidPropSet != AMPROPSETID_Pin) return E_PROP_SET_UNSUPPORTED;
  if (dwPropID != AMPROPERTY_PIN_CATEGORY) return E_PROP_ID_UNSUPPORTED;
  if (pTypeSupport) *pTypeSupport = KSPROPERTY_SUPPORT_GET;
  return S_OK;
}

// ---- IQualityControl ----

STDMETHODIMP PhoneCamDShowPin::Notify(IBaseFilter*, Quality) { return S_OK; }
STDMETHODIMP PhoneCamDShowPin::SetSink(IQualityControl*) { return S_OK; }

// ---- Push Worker Lifecycle ----

bool PhoneCamDShowPin::WaitPacing100ns(LONGLONG wait100ns) {
  if (wait100ns <= 0) return true;
  if (paceTimer_) {
    LARGE_INTEGER due{};
    due.QuadPart = -wait100ns;
    if (SetWaitableTimer(paceTimer_, &due, 0, nullptr, nullptr, FALSE)) {
      if (stopEvent_) {
        HANDLE handles[2] = {stopEvent_, paceTimer_};
        const DWORD res = WaitForMultipleObjects(2, handles, FALSE, INFINITE);
        return res == (WAIT_OBJECT_0 + 1);
      }
      WaitForSingleObject(paceTimer_, INFINITE);
      return true;
    }
  }
  const DWORD ms = static_cast<DWORD>(std::max<LONGLONG>(1, wait100ns / 10000));
  if (stopEvent_) {
    return WaitForSingleObject(stopEvent_, ms) == WAIT_TIMEOUT;
  }
  Sleep(ms);
  return true;
}

HRESULT PhoneCamDShowPin::Active() {
  std::lock_guard<std::mutex> lock(mutex_);
  if (!connectedPin_ || !memInputPin_ || !allocator_) {
    return S_OK;
  }
  if (threadRunning_.load(std::memory_order_acquire)) {
    return S_OK;
  }

  const HRESULT hr = allocator_->Commit();
  if (FAILED(hr)) return hr;

  if (stopEvent_) ResetEvent(stopEvent_);
  haveLastLive_ = false;
  lastLiveTickMs_ = 0;
  shmOpened_ = frameReader_.Open(phonecam::shm::SectionName());

  threadRunning_.store(true, std::memory_order_release);
  workerThread_ = std::thread(&PhoneCamDShowPin::WorkerLoop, this);
  return S_OK;
}

HRESULT PhoneCamDShowPin::Inactive() {
  IMemAllocator* allocToDecommit = nullptr;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    streamingActive_.store(false, std::memory_order_release);
    if (stopEvent_) SetEvent(stopEvent_);
    allocToDecommit = allocator_;
    if (allocToDecommit) allocToDecommit->AddRef();
  }

  if (allocToDecommit) {
    allocToDecommit->Decommit();
    allocToDecommit->Release();
  }

  if (workerThread_.joinable()) {
    workerThread_.join();
  }
  threadRunning_.store(false, std::memory_order_release);

  std::lock_guard<std::mutex> lock(mutex_);
  if (frameReader_.IsOpen()) {
    frameReader_.Close();
  }
  shmOpened_ = false;
  haveLastLive_ = false;
  return S_OK;
}

void PhoneCamDShowPin::OnRun(REFERENCE_TIME tStart) {
  runStartTime_ = tStart;
  streamingActive_.store(true, std::memory_order_release);
}

void PhoneCamDShowPin::OnPause() {
  streamingActive_.store(false, std::memory_order_release);
}

void PhoneCamDShowPin::WorkerLoop() {
  const HRESULT comHr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);

  VideoFormatDesc fmt{};
  bool rgbTopDown = false;
  IMemAllocator* allocator = nullptr;
  IMemInputPin* memInput = nullptr;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    fmt = activeFormat_;
    rgbTopDown = activeRgbTopDown_;
    allocator = allocator_;
    memInput = memInputPin_;
    if (allocator) allocator->AddRef();
    if (memInput) memInput->AddRef();
  }

  if (!allocator || !memInput) {
    if (allocator) allocator->Release();
    if (memInput) memInput->Release();
    if (SUCCEEDED(comHr)) CoUninitialize();
    return;
  }

  const uint32_t outW = fmt.width;
  const uint32_t outH = fmt.height;
  const uint32_t expectedOutBytes = BytesForFormat(fmt);
  const size_t nv12OutBytes = static_cast<size_t>(phonecam::shm::Nv12Size64(outW, outH));
  const REFERENCE_TIME frameDur = fmt.avgTimePerFrame;

  LONGLONG nextDue100ns = 0;
  LONGLONG lastDeliver100ns = 0;
  REFERENCE_TIME sampleTime = 0;
  uint64_t lastDeliveredFrameIndex = 0;
  bool lastDeliveredLive = false;
  bool firstSample = true;

  constexpr LONGLONG kLivePollSlice100ns = 10000;  // 1 ms
  constexpr LONGLONG kIdlePollSlice100ns = 40000;  // 4 ms

  while (stopEvent_ && WaitForSingleObject(stopEvent_, 0) == WAIT_TIMEOUT) {
    if (!streamingActive_.load(std::memory_order_acquire)) {
      if (!WaitPacing100ns(50000)) break;  // 5 ms while paused
      nextDue100ns = 0;
      continue;
    }

    // Pace to negotiated frame interval while waking promptly on fresh SHM frames.
    for (;;) {
      const LONGLONG now = Now100ns();
      if (nextDue100ns == 0 || now >= nextDue100ns) break;

      const LONGLONG remaining = nextDue100ns - now;
      LONGLONG sleep100ns = 0;
      if (!forceTestPattern_ && shmOpened_ && frameReader_.HasNewFrame(lastDeliveredFrameIndex)) {
        LONGLONG minDue = 0;
        if (lastDeliveredLive) {
          minDue = lastDeliver100ns + (frameDur * 7LL) / 8LL;
        } else if (lastDeliver100ns > 0 &&
                   frameReader_.Peek().state != phonecam::shm::FrameState::kLive) {
          minDue = lastDeliver100ns + frameDur;
        }
        if (minDue == 0 || now >= minDue) break;
        const LONGLONG untilMin = minDue - now;
        sleep100ns = std::min(untilMin, remaining);
      } else {
        const LONGLONG slice = shmOpened_ ? kLivePollSlice100ns : kIdlePollSlice100ns;
        sleep100ns = std::min(remaining, slice);
      }

      if (!WaitPacing100ns(sleep100ns)) goto exit_loop;
    }

    if (stopEvent_ && WaitForSingleObject(stopEvent_, 0) != WAIT_TIMEOUT) break;
    if (!streamingActive_.load(std::memory_order_acquire)) continue;

    const LONGLONG deliverStart100ns = Now100ns();
    const bool wasNewFrame =
        !forceTestPattern_ && shmOpened_ && frameReader_.HasNewFrame(lastDeliveredFrameIndex);

    // 1. Read shared-memory NV12 frame or resolve 3s fail-safe slate / black frame.
    const uint8_t* nv12Ptr = nullptr;
    const uint64_t nowMs = GetTickCount64();

    if (!forceTestPattern_) {
      if (!shmOpened_) {
        shmOpened_ = frameReader_.Open(phonecam::shm::SectionName());
      }
      if (shmOpened_ && frameReader_.IsStale()) {
        frameReader_.Close();
        shmOpened_ = frameReader_.Open(phonecam::shm::SectionName());
      }

      if (shmOpened_) {
        phonecam::shm::FrameReader::Snapshot snap{};
        const bool readOk = frameReader_.Read(&shmBuffer_, &snap);
        const bool stateLive =
            readOk && snap.state == phonecam::shm::FrameState::kLive &&
            snap.width > 0 && snap.height > 0 &&
            snap.width <= 7680u && snap.height <= 4320u;
        if (readOk && !stateLive) {
          // Track non-live/disconnected frame index so HasNewFrame() returns false
          // on repeated disconnect reads instead of busy-spinning.
          lastDeliveredFrameIndex = snap.frameIndex;
        }
        if (stateLive) {
          const uint64_t srcBytes = phonecam::shm::Nv12Size64(snap.width, snap.height);
          if (srcBytes > 0 && srcBytes <= shmBuffer_.size()) {
            // Only a genuinely new frame counts as live for the fail-safe
            // hold below. Re-reading the same frameIndex on every paced
            // delivery must not refresh `lastLiveTickMs_`, or the 3s hold
            // would never expire while the stale frame stays in the buffer.
            const bool isNewFrame = snap.frameIndex != lastDeliveredFrameIndex;
            lastDeliveredFrameIndex = snap.frameIndex;
            if (!isNewFrame) {
              // Duplicate of the last live frame: leave `nv12Ptr` null so
              // the fail-safe slate replays `lastLiveNv12_` (identical
              // pixels) until `kFailSafeHoldMs` elapses, then solid black.
            } else if (snap.width == outW && snap.height == outH &&
                       shmBuffer_.size() >= nv12OutBytes) {
              nv12Ptr = shmBuffer_.data();
            } else {
              scaledNv12_.resize(nv12OutBytes);
              phonecam::nv12::Scale(shmBuffer_.data(), snap.width, snap.height,
                                    scaledNv12_.data(), outW, outH);
              nv12Ptr = scaledNv12_.data();
            }
            if (nv12Ptr != nullptr && (snap.mirror || snap.rotation != 0)) {
              transformedNv12_.resize(nv12OutBytes);
              phonecam::nv12::Transform(nv12Ptr, outW, outH, snap.mirror, snap.rotation,
                                        transformedNv12_.data());
              nv12Ptr = transformedNv12_.data();
            }
            if (nv12Ptr != nullptr) {
              lastLiveNv12_.assign(nv12Ptr, nv12Ptr + nv12OutBytes);
              lastLiveWidth_ = outW;
              lastLiveHeight_ = outH;
              lastLiveMirror_ = snap.mirror;
              lastLiveRotation_ = snap.rotation;
              haveLastLive_ = true;
              lastLiveTickMs_ = nowMs;
            }
          }
        }
      }
    }

    lastDeliveredLive = (nv12Ptr != nullptr);

    if (nv12Ptr == nullptr) {
      if (forceTestPattern_) {
        if (fallbackNv12_.size() != nv12OutBytes) {
          phonecam::vcam::GenerateColorBarsNV12(outW, outH, &fallbackNv12_);
        }
        nv12Ptr = fallbackNv12_.data();
      } else if (haveLastLive_ &&
                 lastLiveWidth_ == outW &&
                 lastLiveHeight_ == outH &&
                 lastLiveNv12_.size() == nv12OutBytes &&
                 (nowMs - lastLiveTickMs_) < kFailSafeHoldMs) {
        // 3.0-second fail-safe slate: hold last valid live frame across transient link loss.
        nv12Ptr = lastLiveNv12_.data();
      } else {
        // After 3 seconds of link loss (or disconnected), output solid black NV12 frame.
        if (haveLastLive_) {
          FillSolidBlackNv12(outW, outH, &fallbackNv12_);
          haveLastLive_ = false;
        } else if (fallbackNv12_.size() != nv12OutBytes) {
          phonecam::vcam::GenerateDisconnectedNV12(outW, outH, &fallbackNv12_);
        }
        nv12Ptr = fallbackNv12_.data();
      }
    }

    // 2. Allocate downstream IMediaSample and write negotiated pixel format.
    IMediaSample* sample = nullptr;
    const HRESULT bufHr = allocator->GetBuffer(&sample, nullptr, nullptr, 0);
    if (FAILED(bufHr) || !sample) {
      if (!WaitPacing100ns(10000)) break;
      continue;
    }

    BYTE* dst = nullptr;
    const long dstCap = sample->GetSize();
    if (SUCCEEDED(sample->GetPointer(&dst)) && dst != nullptr &&
        dstCap >= static_cast<long>(expectedOutBytes)) {
      switch (fmt.format) {
        case PixelFormat::kNv12:
          std::memcpy(dst, nv12Ptr, nv12OutBytes);
          break;
        case PixelFormat::kYuy2:
          ConvertNv12ToYuy2(nv12Ptr, outW, outH, dst);
          break;
        case PixelFormat::kRgb24:
          ConvertNv12ToRgb24(nv12Ptr, outW, outH, rgbTopDown, dst);
          break;
      }

      sample->SetActualDataLength(static_cast<long>(expectedOutBytes));
      sample->SetSyncPoint(TRUE);
      sample->SetDiscontinuity(firstSample ? TRUE : FALSE);
      firstSample = false;

      REFERENCE_TIME rtStart = sampleTime;
      REFERENCE_TIME rtStop = sampleTime + frameDur;
      sample->SetTime(&rtStart, &rtStop);
      sampleTime = rtStop;

      const HRESULT recvHr = memInput->Receive(sample);
      sample->Release();

      if (recvHr != S_OK) {
        // Downstream rejected sample (e.g. graph stopping or flushing).
        if (FAILED(recvHr) || recvHr == S_FALSE) {
          if (!WaitPacing100ns(10000)) break;
          continue;
        }
      }

      lastDeliver100ns = deliverStart100ns;
      if (wasNewFrame || nextDue100ns == 0 || deliverStart100ns > nextDue100ns + frameDur) {
        nextDue100ns = deliverStart100ns + frameDur;
      } else {
        nextDue100ns += frameDur;
      }
    } else {
      sample->Release();
    }
  }

exit_loop:
  memInput->Release();
  allocator->Release();
  if (SUCCEEDED(comHr)) CoUninitialize();
}

// ============================================================================
// PhoneCamDShowFilter
// ============================================================================

PhoneCamDShowFilter::PhoneCamDShowFilter() {
  AddRefModule();
  pin_ = new PhoneCamDShowPin(this);
}

PhoneCamDShowFilter::~PhoneCamDShowFilter() {
  Stop();
  if (pin_) {
    delete pin_;
    pin_ = nullptr;
  }
  if (clock_) {
    clock_->Release();
    clock_ = nullptr;
  }
  ReleaseModule();
}

STDMETHODIMP PhoneCamDShowFilter::QueryInterface(REFIID riid, void** ppv) {
  if (!ppv) return E_POINTER;
  *ppv = nullptr;
  if (riid == IID_IUnknown || riid == IID_IPersist ||
      riid == IID_IMediaFilter || riid == IID_IBaseFilter) {
    *ppv = static_cast<IBaseFilter*>(this);
  } else if (riid == IID_IAMFilterMiscFlags) {
    *ppv = static_cast<IAMFilterMiscFlags*>(this);
  } else {
    return E_NOINTERFACE;
  }
  AddRef();
  return S_OK;
}

STDMETHODIMP_(ULONG) PhoneCamDShowFilter::AddRef() {
  return refCount_.fetch_add(1, std::memory_order_relaxed) + 1;
}

STDMETHODIMP_(ULONG) PhoneCamDShowFilter::Release() {
  const ULONG count = refCount_.fetch_sub(1, std::memory_order_acq_rel) - 1;
  if (count == 0) delete this;
  return count;
}

STDMETHODIMP PhoneCamDShowFilter::GetClassID(CLSID* pClassID) {
  if (!pClassID) return E_POINTER;
  *pClassID = CLSID_PhoneCamDirectShowCamera;
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::Stop() {
  {
    std::lock_guard<std::mutex> lock(stateMutex_);
    if (state_.load(std::memory_order_acquire) == State_Stopped) return S_OK;
    state_.store(State_Stopped, std::memory_order_release);
  }
  if (pin_) {
    return pin_->Inactive();
  }
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::Pause() {
  FILTER_STATE prev{};
  {
    std::lock_guard<std::mutex> lock(stateMutex_);
    prev = state_.load(std::memory_order_acquire);
    state_.store(State_Paused, std::memory_order_release);
  }
  if (pin_) {
    if (prev == State_Stopped) {
      const HRESULT hr = pin_->Active();
      if (FAILED(hr)) {
        state_.store(State_Stopped, std::memory_order_release);
        return hr;
      }
    }
    pin_->OnPause();
  }
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::Run(REFERENCE_TIME tStart) {
  FILTER_STATE prev{};
  {
    std::lock_guard<std::mutex> lock(stateMutex_);
    prev = state_.load(std::memory_order_acquire);
    state_.store(State_Running, std::memory_order_release);
  }
  if (pin_) {
    if (prev == State_Stopped) {
      const HRESULT hr = pin_->Active();
      if (FAILED(hr)) {
        state_.store(State_Stopped, std::memory_order_release);
        return hr;
      }
    }
    pin_->OnRun(tStart);
  }
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::GetState(DWORD, FILTER_STATE* State) {
  if (!State) return E_POINTER;
  const FILTER_STATE cur = state_.load(std::memory_order_acquire);
  *State = cur;
  // Live DirectShow sources return VFW_S_CANT_CUE while paused so the Filter
  // Graph Manager does not block waiting for pre-roll samples.
  return (cur == State_Paused) ? VFW_S_CANT_CUE : S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::SetSyncSource(IReferenceClock* pClock) {
  std::lock_guard<std::mutex> lock(stateMutex_);
  if (clock_) clock_->Release();
  clock_ = pClock;
  if (clock_) clock_->AddRef();
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::GetSyncSource(IReferenceClock** pClock) {
  if (!pClock) return E_POINTER;
  std::lock_guard<std::mutex> lock(stateMutex_);
  *pClock = clock_;
  if (*pClock) (*pClock)->AddRef();
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::EnumPins(IEnumPins** ppEnum) {
  if (!ppEnum) return E_POINTER;
  *ppEnum = new (std::nothrow) PhoneCamEnumPins(pin_, 0);
  return (*ppEnum != nullptr) ? S_OK : E_OUTOFMEMORY;
}

STDMETHODIMP PhoneCamDShowFilter::FindPin(LPCWSTR Id, IPin** ppPin) {
  if (!Id || !ppPin) return E_POINTER;
  *ppPin = nullptr;
  if (wcscmp(Id, kCapturePinId) == 0 && pin_ != nullptr) {
    *ppPin = static_cast<IPin*>(pin_);
    pin_->AddRef();
    return S_OK;
  }
  return VFW_E_NOT_FOUND;
}

STDMETHODIMP PhoneCamDShowFilter::QueryFilterInfo(FILTER_INFO* pInfo) {
  if (!pInfo) return E_POINTER;
  std::lock_guard<std::mutex> lock(stateMutex_);
  wcsncpy_s(pInfo->achName, MAX_FILTER_NAME, filterName_.c_str(), _TRUNCATE);
  pInfo->pGraph = graph_;
  if (pInfo->pGraph) pInfo->pGraph->AddRef();
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR pName) {
  std::lock_guard<std::mutex> lock(stateMutex_);
  graph_ = pGraph;  // Non-owning per DirectShow contract
  if (pName && pName[0] != L'\0') {
    filterName_ = pName;
  } else {
    filterName_ = kDirectShowCameraFriendlyName;
  }
  return S_OK;
}

STDMETHODIMP PhoneCamDShowFilter::QueryVendorInfo(LPWSTR* pVendorInfo) {
  if (pVendorInfo) *pVendorInfo = nullptr;
  return E_NOTIMPL;
}

STDMETHODIMP_(ULONG) PhoneCamDShowFilter::GetMiscFlags() {
  return AM_FILTER_MISC_FLAGS_IS_SOURCE;
}

// ============================================================================
// PhoneCamDShowClassFactory
// ============================================================================

PhoneCamDShowClassFactory::PhoneCamDShowClassFactory() { AddRefModule(); }
PhoneCamDShowClassFactory::~PhoneCamDShowClassFactory() { ReleaseModule(); }

STDMETHODIMP PhoneCamDShowClassFactory::QueryInterface(REFIID riid, void** ppv) {
  if (!ppv) return E_POINTER;
  *ppv = nullptr;
  if (riid == IID_IUnknown || riid == IID_IClassFactory) {
    *ppv = static_cast<IClassFactory*>(this);
    AddRef();
    return S_OK;
  }
  return E_NOINTERFACE;
}

STDMETHODIMP_(ULONG) PhoneCamDShowClassFactory::AddRef() {
  return refCount_.fetch_add(1, std::memory_order_relaxed) + 1;
}

STDMETHODIMP_(ULONG) PhoneCamDShowClassFactory::Release() {
  const ULONG count = refCount_.fetch_sub(1, std::memory_order_acq_rel) - 1;
  if (count == 0) delete this;
  return count;
}

STDMETHODIMP PhoneCamDShowClassFactory::CreateInstance(IUnknown* pUnkOuter,
                                                       REFIID riid, void** ppv) {
  if (pUnkOuter != nullptr) return CLASS_E_NOAGGREGATION;
  if (!ppv) return E_POINTER;
  *ppv = nullptr;

  auto* filter = new (std::nothrow) PhoneCamDShowFilter();
  if (!filter) return E_OUTOFMEMORY;
  const HRESULT hr = filter->QueryInterface(riid, ppv);
  filter->Release();
  return hr;
}

STDMETHODIMP PhoneCamDShowClassFactory::LockServer(BOOL fLock) {
  if (fLock) {
    AddRefModule();
  } else {
    ReleaseModule();
  }
  return S_OK;
}

}  // namespace phonecam::dshow
