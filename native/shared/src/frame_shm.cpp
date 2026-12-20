#include "phonecam/frame_shm.hpp"

#include <aclapi.h>
#include <sddl.h>
#include <windows.h>

#include <atomic>

#pragma comment(lib, "advapi32.lib")
namespace phonecam::shm {
namespace {
constexpr size_t kHeaderBytes = sizeof(FrameHeader);

/**
 * Why the last `FrameWriter::Open` failed, for the caller to log.
 *
 * "couldn't create the shared frame buffer" on its own is unactionable: the
 * failure can be a file permission, a mapping that another process still holds,
 * or an ACL that could not be applied, and those have different fixes. The
 * string is set at the point of failure, where the error code is still live.
 */
inline std::string& LastError() {
  thread_local std::string message;
  return message;
}

size_t SectionBytes(uint32_t width, uint32_t height) {
  return kHeaderBytes + Nv12Size(width, height);
}

bool IsReparsePointPath(const std::wstring& path) {
  const DWORD attrs = GetFileAttributesW(path.c_str());
  return attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
}

bool IsReparsePointHandle(HANDLE handle) {
  BY_HANDLE_FILE_INFORMATION info{};
  if (!GetFileInformationByHandle(handle, &info)) return false;
  return (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
}

bool ApplySddlAclHandle(HANDLE handle, const wchar_t* sddl, const char* targetLabel,
                        bool tolerateWriteDacDenied, DWORD* outError = nullptr) {
  PSECURITY_DESCRIPTOR descriptor = nullptr;
  if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
          sddl, SDDL_REVISION_1, &descriptor, nullptr)) {
    const DWORD err = GetLastError();
    if (outError != nullptr) *outError = err;
    LastError() = std::string("the ") + targetLabel + " ACL could not be built (error " +
                  std::to_string(err) + ")";
    return false;
  }
  const BOOL applied = SetKernelObjectSecurity(
      handle, DACL_SECURITY_INFORMATION, descriptor);
  const DWORD error = applied == TRUE ? 0 : GetLastError();
  LocalFree(descriptor);
  if (applied != TRUE) {
    if (outError != nullptr) *outError = error;
    if (tolerateWriteDacDenied && error == ERROR_ACCESS_DENIED) {
      return true;
    }
    if (error == ERROR_ACCESS_DENIED) {
      LastError() = std::string("Access is denied applying the ") + targetLabel +
                    " ACL (error " + std::to_string(error) + ")";
    } else {
      LastError() = std::string("the ") + targetLabel + " ACL could not be applied (error " +
                    std::to_string(error) + ")";
    }
    return false;
  }
  if (outError != nullptr) *outError = 0;
  return true;
}

bool ApplyDirSddlAcl(const std::wstring& dirPath, bool tolerateWriteDacDenied,
                     DWORD* outError = nullptr) {
  if (IsReparsePointPath(dirPath)) {
    LastError() = "refusing to use reparse point as framebuffer directory";
    return false;
  }
  HANDLE dirHandle = CreateFileW(
      dirPath.c_str(), WRITE_DAC, FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr,
      OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
  if (dirHandle == INVALID_HANDLE_VALUE) {
    const DWORD err = GetLastError();
    if (outError != nullptr) *outError = err;
    if (tolerateWriteDacDenied && err == ERROR_ACCESS_DENIED) {
      return true;
    }
    LastError() = std::string("the framebuffer directory ACL could not be applied (error ") +
                  std::to_string(err) + ")";
    return false;
  }
  if (IsReparsePointHandle(dirHandle)) {
    CloseHandle(dirHandle);
    LastError() = "refusing to use reparse point as framebuffer directory";
    return false;
  }
  const bool ok = ApplySddlAclHandle(dirHandle, kBufferDirSddl, "framebuffer directory",
                                     tolerateWriteDacDenied, outError);
  CloseHandle(dirHandle);
  return ok;
}

bool GrantFrameServerRead(HANDLE file, bool isFresh) {
  // LocalService gets read *and* write to interlocked-update `readers`;
  // Interactive Users (IU) gets read *and* write so unelevated desktop
  // sessions can publish even if the file was created elevated; Authenticated
  // Users (AU) is intentionally excluded to prevent cross-user eavesdropping.
  return ApplySddlAclHandle(file, kBufferSddl, "frame buffer", !isFresh);
}

std::wstring ParentDirectory(const std::wstring& path) {
  const size_t slash = path.find_last_of(L"\\/");
  if (slash == std::wstring::npos || slash == 0) return L"";
  return path.substr(0, slash);
}

bool EndsWithPhoneCamDir(const std::wstring& dir) {
  const size_t slash = dir.find_last_of(L"\\/");
  const wchar_t* name = slash == std::wstring::npos ? dir.c_str() : dir.c_str() + slash + 1;
  return _wcsicmp(name, L"PhoneCam") == 0;
}

HANDLE OpenOrRecoverWritableFile(const std::wstring& path, bool* outIsFresh) {
  if (outIsFresh != nullptr) *outIsFresh = false;
  if (IsReparsePointPath(path)) {
    LastError() = "refusing to open reparse point as frame buffer";
    return INVALID_HANDLE_VALUE;
  }
  const DWORD attrsBefore = GetFileAttributesW(path.c_str());
  const bool existed = (attrsBefore != INVALID_FILE_ATTRIBUTES);
  const DWORD openFlags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT;
  const DWORD rwDac = GENERIC_READ | GENERIC_WRITE | WRITE_DAC;
  const DWORD rwOnly = GENERIC_READ | GENERIC_WRITE;

  HANDLE file = CreateFileW(path.c_str(), rwDac,
      FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_ALWAYS, openFlags, nullptr);
  bool isFresh = !existed;
  if (file == INVALID_HANDLE_VALUE) {
    const DWORD firstErr = GetLastError();
    if (firstErr == ERROR_ACCESS_DENIED && existed) {
      file = CreateFileW(path.c_str(), rwOnly,
          FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, openFlags, nullptr);
      if (file != INVALID_HANDLE_VALUE) {
        isFresh = false;
      } else if (DeleteFileW(path.c_str())) {
        file = CreateFileW(path.c_str(), rwDac,
            FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_ALWAYS, openFlags, nullptr);
        if (file != INVALID_HANDLE_VALUE) {
          isFresh = true;
        }
      } else if (GetLastError() == ERROR_SHARING_VIOLATION) {
        LastError() = "Access is denied (the frame buffer file is held open by a camera consumer)";
        return INVALID_HANDLE_VALUE;
      }
    }
    if (file == INVALID_HANDLE_VALUE) {
      if (firstErr == ERROR_ACCESS_DENIED) {
        LastError() = "the frame buffer file could not be opened: Access is denied (error 5)";
      } else {
        LastError() = "the frame buffer file could not be opened (error " +
                      std::to_string(firstErr) + ")";
      }
      return INVALID_HANDLE_VALUE;
    }
  }
  if (IsReparsePointHandle(file)) {
    CloseHandle(file);
    LastError() = "refusing to open reparse point as frame buffer";
    return INVALID_HANDLE_VALUE;
  }
  if (!isFresh) {
    LARGE_INTEGER sz{};
    if (GetFileSizeEx(file, &sz) && sz.QuadPart == 0) {
      isFresh = true;
    }
  }
  if (outIsFresh != nullptr) *outIsFresh = isFresh;
  return file;
}

}  // namespace

FrameWriter::~FrameWriter() { Close(); }

std::string LastWriterError() { return LastError(); }

bool EnsureFrameBufferPermissions() {
  LastError().clear();
  const std::wstring dir = L"C:\\ProgramData\\PhoneCam";
  const std::wstring path = SectionName();

  if (!CreateDirectoryW(dir.c_str(), nullptr)) {
    const DWORD err = GetLastError();
    if (err != ERROR_ALREADY_EXISTS) {
      LastError() = (err == ERROR_ACCESS_DENIED)
          ? "Access is denied creating C:\\ProgramData\\PhoneCam"
          : "could not create C:\\ProgramData\\PhoneCam (error " + std::to_string(err) + ")";
      return false;
    }
  }

  DWORD dirAclErr = 0;
  (void)ApplyDirSddlAcl(dir, true, &dirAclErr);

  if (IsReparsePointPath(path)) {
    LastError() = "refusing to open reparse point as frame buffer";
    return false;
  }
  const DWORD attrs = GetFileAttributesW(path.c_str());
  const bool exists = attrs != INVALID_FILE_ATTRIBUTES && !(attrs & FILE_ATTRIBUTE_DIRECTORY);
  const DWORD openFlags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT;
  if (exists) {
    HANDLE existingFile = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE | WRITE_DAC,
        FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, openFlags, nullptr);
    if (existingFile != INVALID_HANDLE_VALUE) {
      if (IsReparsePointHandle(existingFile)) {
        CloseHandle(existingFile);
        LastError() = "refusing to open reparse point as frame buffer";
        return false;
      }
      DWORD fileAclErr = 0;
      const bool ok = ApplySddlAclHandle(existingFile, kBufferSddl, "frame buffer", false, &fileAclErr);
      CloseHandle(existingFile);
      return ok;
    }
    const DWORD openErr = GetLastError();
    if (openErr == ERROR_ACCESS_DENIED) {
      HANDLE testRw = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE,
          FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, openFlags, nullptr);
      if (testRw != INVALID_HANDLE_VALUE) {
        const bool isReparse = IsReparsePointHandle(testRw);
        CloseHandle(testRw);
        if (isReparse) {
          LastError() = "refusing to open reparse point as frame buffer";
          return false;
        }
        return true;
      }
      if (GetLastError() == ERROR_ACCESS_DENIED && DeleteFileW(path.c_str())) {
        HANDLE recreated = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE | WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_ALWAYS, openFlags, nullptr);
        if (recreated != INVALID_HANDLE_VALUE) {
          if (IsReparsePointHandle(recreated)) {
            CloseHandle(recreated);
            LastError() = "refusing to open reparse point as frame buffer";
            return false;
          }
          const uint64_t prealloc = kHeaderBytes + Nv12Size64(3840, 2160);
          LARGE_INTEGER size{};
          size.QuadPart = static_cast<LONGLONG>(prealloc);
          (void)SetFilePointerEx(recreated, size, nullptr, FILE_BEGIN);
          (void)SetEndOfFile(recreated);
          const bool ok = ApplySddlAclHandle(recreated, kBufferSddl, "frame buffer", false);
          CloseHandle(recreated);
          return ok;
        }
      }
      LastError() = "Access is denied updating frame buffer permissions";
    }
    return false;
  }

  HANDLE created = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE | WRITE_DAC,
      FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, CREATE_NEW, openFlags, nullptr);
  if (created == INVALID_HANDLE_VALUE) {
    const DWORD err = GetLastError();
    LastError() = (err == ERROR_ACCESS_DENIED)
        ? "Access is denied creating the frame buffer file"
        : "could not create the frame buffer file (error " + std::to_string(err) + ")";
    return false;
  }
  if (IsReparsePointHandle(created)) {
    CloseHandle(created);
    LastError() = "refusing to open reparse point as frame buffer";
    return false;
  }

  LARGE_INTEGER existing{};
  if (GetFileSizeEx(created, &existing) && existing.QuadPart == 0) {
    const uint64_t prealloc = kHeaderBytes + Nv12Size64(3840, 2160);
    LARGE_INTEGER size{};
    size.QuadPart = static_cast<LONGLONG>(prealloc);
    (void)SetFilePointerEx(created, size, nullptr, FILE_BEGIN);
    (void)SetEndOfFile(created);
  }
  const bool ok = ApplySddlAclHandle(created, kBufferSddl, "frame buffer", false);
  CloseHandle(created);
  return ok;
}

bool FrameWriter::Open(const std::wstring& path, uint32_t width, uint32_t height) {
  Close();
  LastError().clear();
  if (width == 0 || height == 0) {
    LastError() = "the frame size is zero";
    return false;
  }
  const std::wstring parentDir = ParentDirectory(path);
  if (!parentDir.empty()) {
    CreateDirectoryW(parentDir.c_str(), nullptr);
    if (IsReparsePointPath(parentDir)) {
      LastError() = "refusing to use reparse point as framebuffer directory";
      return false;
    }
    if (EndsWithPhoneCamDir(parentDir)) {
      if (!ApplyDirSddlAcl(parentDir, true)) {
        return false;
      }
    }
  }
  const size_t bytes = SectionBytes(width, height);
  const size_t prealloc = static_cast<size_t>(kHeaderBytes + Nv12Size64(3840, 2160));
  const size_t needed = bytes > prealloc ? bytes : prealloc;
  bool isFresh = false;
  HANDLE file = OpenOrRecoverWritableFile(path, &isFresh);
  if (file == INVALID_HANDLE_VALUE) {
    return false;
  }

  // Grow only, never shrink.
  //
  // The virtual camera DLL lives in the Frame Server process and keeps its own
  // view of this file open for as long as the camera is in use. Windows refuses
  // to truncate a file that another process has mapped (ERROR_USER_MAPPED_FILE),
  // so shrinking it here — which is what a resolution step *down* does — made
  // this Open fail, and the core then had no frame buffer at all: a permanent
  // placeholder after the adaptive ladder moved one rung down. Leaving the file
  // at its largest size costs a few unused megabytes and lets the reader's
  // existing mapping stay valid; the header's capacity is what bounds a read,
  // not the file size.
  LARGE_INTEGER existing{};
  if (!GetFileSizeEx(file, &existing)) {
    LastError() = "the frame buffer size could not be read (error " +
                  std::to_string(GetLastError()) + ")";
    CloseHandle(file);
    return false;
  }
  if (static_cast<uint64_t>(existing.QuadPart) < needed) {
    LARGE_INTEGER size{};
    size.QuadPart = static_cast<LONGLONG>(needed);
    if (!SetFilePointerEx(file, size, nullptr, FILE_BEGIN) || !SetEndOfFile(file)) {
      // ERROR_USER_MAPPED_FILE lands here: another process still has a view of
      // this file, so it cannot be extended. Worth naming, because the fix is
      // to stop the consumer that holds it, not to retry.
      LastError() = "the frame buffer could not be grown to " + std::to_string(needed) +
                    " bytes (error " + std::to_string(GetLastError()) + ")";
      CloseHandle(file);
      return false;
    }
  }
  if (!GrantFrameServerRead(file, isFresh)) {
    CloseHandle(file);
    return false;
  }
  // The mapping object is created at the file's *current* size (0,0 means "as
  // large as the file"), not at `bytes`.
  //
  // The file only ever grows, so after a resolution step down it is still sized
  // for the larger stream that ran before. Creating the mapping at the smaller
  // `bytes` and then mapping the whole file would fail outright — a view can
  // never be larger than the mapping object it comes from — and that is a core
  // with no frame buffer at all and a permanent placeholder. The header's
  // `capacity` is what delimits a frame, so a larger view is harmless.
  HANDLE mapping = CreateFileMappingW(file, nullptr, PAGE_READWRITE, 0, 0, nullptr);
  if (mapping == nullptr) {
    LastError() = "the frame buffer could not be mapped (error " +
                  std::to_string(GetLastError()) + ")";
    CloseHandle(file);
    return false;
  }
  LARGE_INTEGER fileSize{};
  if (!GetFileSizeEx(file, &fileSize) || fileSize.QuadPart < static_cast<LONGLONG>(bytes)) {
    LastError() = "the frame buffer is smaller than the frame it must hold";
    CloseHandle(mapping);
    CloseHandle(file);
    return false;
  }
  void* view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0,
                             static_cast<size_t>(fileSize.QuadPart));
  if (view == nullptr) {
    LastError() = "the frame buffer view could not be created (error " +
                  std::to_string(GetLastError()) + ")";
    CloseHandle(mapping);
    CloseHandle(file);
    return false;
  }
  backingFile_ = file;
  mapping_ = mapping;
  base_ = static_cast<uint8_t*>(view);
  header_ = reinterpret_cast<FrameHeader*>(base_);
  width_ = width;
  height_ = height;

  // SHM-02: Never reset `seq = 0`, `readers`, `mirror`, `rotation`, or
  // `frameIndex` when reopening an existing valid header. Match Rust writer.rs.
  if (header_->magic == kMagic && header_->layoutVersion == kLayoutVersion) {
    if ((header_->seq & 1u) == 0) {
      InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
    }
    std::atomic_thread_fence(std::memory_order_seq_cst);
    header_->width = width;
    header_->height = height;
    header_->strideY = width;
    header_->strideUv = width;
    header_->capacity = Nv12Size(width, height);
    header_->ptsUs = 0;
    header_->state = FrameState::kWaiting;
    header_->payloadBytes = 0;
    std::atomic_thread_fence(std::memory_order_seq_cst);
    InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
    std::atomic_thread_fence(std::memory_order_seq_cst);
    frameIndex_ = header_->frameIndex;
  } else {
    InterlockedExchange(reinterpret_cast<volatile LONG*>(&header_->seq), 1L);
    std::atomic_thread_fence(std::memory_order_seq_cst);
    header_->magic = kMagic;
    header_->layoutVersion = kLayoutVersion;
    header_->width = width;
    header_->height = height;
    header_->strideY = width;
    header_->strideUv = width;
    header_->capacity = Nv12Size(width, height);
    header_->ptsUs = 0;
    header_->frameIndex = 0;
    header_->state = FrameState::kWaiting;
    header_->mirror = 0;
    header_->rotation = 0;
    header_->payloadBytes = 0;
    // `readers` is deliberately not written here.
    std::atomic_thread_fence(std::memory_order_seq_cst);
    InterlockedExchange(reinterpret_cast<volatile LONG*>(&header_->seq), 2L);
    std::atomic_thread_fence(std::memory_order_seq_cst);
    frameIndex_ = 0;
  }
  return true;
}

void FrameWriter::Close() {
  if (base_ != nullptr) { UnmapViewOfFile(base_); base_ = nullptr; header_ = nullptr; }
  if (mapping_ != nullptr) { CloseHandle(static_cast<HANDLE>(mapping_)); mapping_ = nullptr; }
  if (backingFile_ != nullptr) { CloseHandle(static_cast<HANDLE>(backingFile_)); backingFile_ = nullptr; }
  width_ = 0;
  height_ = 0;
}

void FrameWriter::SetTransform(bool mirror, uint32_t rotation) {
  if (header_ == nullptr) return;
  InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
  header_->mirror = mirror ? 1u : 0u;
  header_->rotation = rotation % 360u;
  InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
}

void FrameWriter::Publish(const uint8_t* data, size_t bytes, uint64_t ptsUs, FrameState state) {
  if (header_ == nullptr || data == nullptr || bytes != header_->capacity) return;
  InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
  std::memcpy(base_ + kHeaderBytes, data, bytes);
  header_->ptsUs = ptsUs;
  header_->frameIndex = ++frameIndex_;
  header_->state = state;
  header_->payloadBytes = static_cast<uint32_t>(bytes);
  InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
}

void FrameWriter::PublishState(FrameState state) {
  if (header_ == nullptr) return;
  InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
  header_->state = state;
  header_->frameIndex = ++frameIndex_;
  InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->seq));
}

FrameReader::~FrameReader() { Close(); }

bool FrameReader::Open(const std::wstring& path) {
  Close();
  // The header carries a live reader count, so the reader needs a writable
  // mapping to maintain it. LocalService has read/write on the buffer the core
  // creates, but a buffer created by an older core (or by a policy that only
  // granted read) must still be readable: the camera showing pictures matters
  // more than the count, so fall back to a read-only view and simply do not count
  // this reader. Writing the counter through a read-only mapping is what used to
  // fault the Frame Server on the first live frame.
  if (IsReparsePointPath(path)) {
    return false;
  }
  const DWORD openFlags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT;
  HANDLE file = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE,
      FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, openFlags, nullptr);
  bool writable = file != INVALID_HANDLE_VALUE;
  if (!writable) {
    file = CreateFileW(path.c_str(), GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, openFlags, nullptr);
  }
  if (file == INVALID_HANDLE_VALUE) return false;
  if (IsReparsePointHandle(file)) {
    CloseHandle(file);
    return false;
  }
  HANDLE mapping = CreateFileMappingW(file, nullptr, writable ? PAGE_READWRITE : PAGE_READONLY,
                                      0, 0, nullptr);
  if (mapping == nullptr && writable) {
    // The file opened for writing but cannot be mapped writable (a read-only
    // volume, or a race with the writer recreating it). Show pictures anyway.
    CloseHandle(file);
    writable = false;
    file = CreateFileW(path.c_str(), GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING, openFlags, nullptr);
    if (file != INVALID_HANDLE_VALUE) {
      if (IsReparsePointHandle(file)) {
        CloseHandle(file);
        return false;
      }
      mapping = CreateFileMappingW(file, nullptr, PAGE_READONLY, 0, 0, nullptr);
    }
  }
  if (mapping == nullptr) {
    if (file != INVALID_HANDLE_VALUE) CloseHandle(file);
    return false;
  }
  void* view = MapViewOfFile(mapping, writable ? FILE_MAP_ALL_ACCESS : FILE_MAP_READ, 0, 0, 0);
  if (view == nullptr) { CloseHandle(mapping); CloseHandle(file); return false; }
  auto* header = reinterpret_cast<FrameHeader*>(view);

  // The header lives at the start of the file, so it can only be read once the
  // view covers it. A mapping shorter than one header means the writer is
  // mid-recreation and this attempt is simply too early.
  MEMORY_BASIC_INFORMATION info{};
  if (VirtualQuery(view, &info, sizeof(info)) == 0 ||
      info.RegionSize < sizeof(FrameHeader)) {
    UnmapViewOfFile(view); CloseHandle(mapping); CloseHandle(file); return false;
  }

  if (header->magic != kMagic || header->layoutVersion != kLayoutVersion) {
    UnmapViewOfFile(view); CloseHandle(mapping); CloseHandle(file); return false;
  }

  backingFile_ = file;
  mapping_ = mapping;
  base_ = static_cast<uint8_t*>(view);
  header_ = header;
  name_ = path;
  mappedBytes_ = info.RegionSize;
  writable_ = writable;
  // Count this reader in the shared header, so the core can report how many
  // apps are using the camera. Written last, after the reader is fully
  // established, and paired with the decrement in Close. Only a writable view
  // can write it; see the comment above.
  if (writable_) {
    InterlockedIncrement(reinterpret_cast<volatile LONG*>(&header_->readers));
  }
  return true;
}

void FrameReader::Close() {
  if (writable_ && header_ != nullptr) {
    // The view is still mapped here, so the header is writable; decrement before
    // unmapping. A reader that never counted itself has nothing to undo.
    InterlockedDecrement(reinterpret_cast<volatile LONG*>(&header_->readers));
  }
  writable_ = false;
  if (base_ != nullptr) { UnmapViewOfFile(base_); base_ = nullptr; header_ = nullptr; }
  if (mapping_ != nullptr) { CloseHandle(static_cast<HANDLE>(mapping_)); mapping_ = nullptr; }
  if (backingFile_ != nullptr) { CloseHandle(static_cast<HANDLE>(backingFile_)); backingFile_ = nullptr; }
  name_.clear();
  mappedBytes_ = 0;
}

bool FrameReader::IsStale() const {
  if (header_ == nullptr) return false;
  const uint64_t needed = static_cast<uint64_t>(kHeaderBytes) + header_->capacity;
  return needed > mappedBytes_;
}

uint32_t FrameReader::MappedCapacity() const {
  if (header_ == nullptr || mappedBytes_ <= kHeaderBytes) return 0;
  const size_t capacity = mappedBytes_ - kHeaderBytes;
  return capacity > 0xFFFFFFFFu ? 0xFFFFFFFFu : static_cast<uint32_t>(capacity);
}

FrameReader::Snapshot FrameReader::Peek() const {
  if (header_ == nullptr) return Snapshot{};
  for (int attempt = 0; attempt < 4; ++attempt) {
    const uint32_t before = header_->seq;
    if (before & 1u) continue;
    std::atomic_thread_fence(std::memory_order_acquire);
    Snapshot local;
    local.width = header_->width;
    local.height = header_->height;
    local.ptsUs = header_->ptsUs;
    local.frameIndex = header_->frameIndex;
    local.state = header_->state;
    local.mirror = header_->mirror != 0;
    local.rotation = header_->rotation;
    std::atomic_thread_fence(std::memory_order_acquire);
    if (before == header_->seq) return local;
  }
  return Snapshot{};
}

bool FrameReader::HasNewFrame(uint64_t lastFrameIndex) const {
  return header_ != nullptr && header_->frameIndex != lastFrameIndex;
}

bool FrameReader::Read(std::vector<uint8_t>* out, Snapshot* snapshot) {
  if (header_ == nullptr || out == nullptr) return false;

  for (int attempt = 0; attempt < 64; ++attempt) {
    const uint32_t before = header_->seq;
    if (before & 1u) { YieldProcessor(); continue; }
    std::atomic_thread_fence(std::memory_order_acquire);

    const uint32_t capacity = header_->capacity;
    Snapshot local;
    local.width = header_->width;
    local.height = header_->height;
    local.ptsUs = header_->ptsUs;
    local.frameIndex = header_->frameIndex;
    local.state = header_->state;
    local.mirror = header_->mirror != 0;
    local.rotation = header_->rotation;

    if (local.width == 0 || local.height == 0 || capacity == 0) {
      std::atomic_thread_fence(std::memory_order_acquire);
      if (before == header_->seq) return false;
      YieldProcessor();
      continue;
    }

    // Verify header capacity matches dimensions before resizing `out`.
    const uint64_t expectedCap64 = Nv12Size64(local.width, local.height);
    if (expectedCap64 == 0 || static_cast<uint64_t>(capacity) != expectedCap64) {
      std::atomic_thread_fence(std::memory_order_acquire);
      if (before == header_->seq) return false;
      YieldProcessor();
      continue;
    }

    // The copy below must stay inside the view. A header whose capacity is larger
    // than the mapping means the writer recreated the file at a bigger size and
    // this reader is still attached to the old one; reading it would fault inside
    // the Frame Server. `IsStale` lets the caller reopen instead.
    if (static_cast<uint64_t>(kHeaderBytes) + capacity > mappedBytes_) {
      std::atomic_thread_fence(std::memory_order_acquire);
      if (before == header_->seq) return false;
      YieldProcessor();
      continue;
    }

    // Grow-only capacity: std::vector::resize shrinks logical size without
    // freeing previously reserved storage (e.g. after dropping from 4K to 1080p).
    out->resize(capacity);
    std::memcpy(out->data(), base_ + kHeaderBytes, capacity);

    std::atomic_thread_fence(std::memory_order_acquire);
    if (before == header_->seq) {
      if (snapshot != nullptr) *snapshot = local;
      lastGood_ = local;
      lastBuffer_ = *out;
      haveLastGood_ = true;
      return true;
    }
  }
  if (haveLastGood_ && !lastBuffer_.empty()) {
    *out = lastBuffer_;
    if (snapshot != nullptr) *snapshot = lastGood_;
    return true;
  }
  return false;
}

}  // namespace phonecam::shm
