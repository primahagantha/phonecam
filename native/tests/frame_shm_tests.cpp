#include "phonecam/frame_shm.hpp"
#include "phonecam/staleness_tracker.hpp"
#include "../virtual-camera/placeholder_generator.hpp"

#include <aclapi.h>
#include <sddl.h>
#include <windows.h>

#include <atomic>
#include <cassert>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <string>
#include <thread>
#include <vector>

namespace {

using phonecam::shm::FrameHeader;
using phonecam::shm::FrameReader;
using phonecam::shm::FrameState;
using phonecam::shm::FrameWriter;
using phonecam::shm::Nv12Size;
using phonecam::shm::StalenessTracker;

#define CHECK(cond)                                                          \
  do {                                                                       \
    if (!(cond)) {                                                           \
      std::fprintf(stderr, "CHECK FAILED at %s:%d: %s\n", __FILE__, __LINE__, \
                   #cond);                                                   \
      return false;                                                          \
    }                                                                        \
  } while (0)

std::wstring MakeTempShmPath() {
  wchar_t tempDir[MAX_PATH] = {0};
  const DWORD len = GetTempPathW(MAX_PATH, tempDir);
  assert(len > 0 && len < MAX_PATH);
  (void)len;
  const DWORD pid = GetCurrentProcessId();
  return std::wstring(tempDir) + L"phonecam-native-test-" + std::to_wstring(pid) + L".bin";
}

bool TestFrameHeaderLayout() {
  static_assert(sizeof(FrameHeader) == 68);
  static_assert(offsetof(FrameHeader, magic) == 0);
  static_assert(offsetof(FrameHeader, layoutVersion) == 4);
  static_assert(offsetof(FrameHeader, width) == 8);
  static_assert(offsetof(FrameHeader, height) == 12);
  static_assert(offsetof(FrameHeader, strideY) == 16);
  static_assert(offsetof(FrameHeader, strideUv) == 20);
  static_assert(offsetof(FrameHeader, capacity) == 24);
  static_assert(offsetof(FrameHeader, ptsUs) == 28);
  static_assert(offsetof(FrameHeader, frameIndex) == 36);
  static_assert(offsetof(FrameHeader, state) == 44);
  static_assert(offsetof(FrameHeader, mirror) == 48);
  static_assert(offsetof(FrameHeader, rotation) == 52);
  static_assert(offsetof(FrameHeader, seq) == 56);
  static_assert(offsetof(FrameHeader, payloadBytes) == 60);
  static_assert(offsetof(FrameHeader, readers) == 64);
  return true;
}

bool TestFrameReaderSeqlockAndSddl() {
  const std::wstring path = MakeTempShmPath();
  DeleteFileW(path.c_str());

  constexpr uint32_t kWidth = 64;
  constexpr uint32_t kHeight = 36;
  const uint32_t nv12Bytes = Nv12Size(kWidth, kHeight);
  CHECK(nv12Bytes == kWidth * kHeight + kWidth * (kHeight / 2));

  {
    FrameWriter writer;
    CHECK(writer.Open(path, kWidth, kHeight));

    // Verify SDDL gives Authenticated Users (AU) read-only (GR/FR), not write (GW/FW),
    // and grants Interactive Users (IU) read+write (GRGW) without GENERIC_ALL.
    PSECURITY_DESCRIPTOR sd = nullptr;
    PACL dacl = nullptr;
    const DWORD secErr = GetNamedSecurityInfoW(
        path.c_str(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, nullptr, nullptr,
        &dacl, nullptr, &sd);
    CHECK(secErr == ERROR_SUCCESS);
    BYTE auSidBuf[SECURITY_MAX_SID_SIZE] = {0};
    DWORD auSidLen = sizeof(auSidBuf);
    CHECK(CreateWellKnownSid(WinAuthenticatedUserSid, nullptr, auSidBuf, &auSidLen));
    BYTE iuSidBuf[SECURITY_MAX_SID_SIZE] = {0};
    DWORD iuSidLen = sizeof(iuSidBuf);
    CHECK(CreateWellKnownSid(WinInteractiveSid, nullptr, iuSidBuf, &iuSidLen));
    ACL_SIZE_INFORMATION aclInfo{};
    CHECK(GetAclInformation(dacl, &aclInfo, sizeof(aclInfo), AclSizeInformation));
    bool foundAuAce = false;
    bool foundIuAce = false;
    for (DWORD i = 0; i < aclInfo.AceCount; ++i) {
      LPVOID aceRaw = nullptr;
      if (GetAce(dacl, i, &aceRaw)) {
        auto* header = static_cast<PACE_HEADER>(aceRaw);
        if (header->AceType == ACCESS_ALLOWED_ACE_TYPE) {
          auto* allowed = static_cast<PACCESS_ALLOWED_ACE>(aceRaw);
          if (EqualSid(&allowed->SidStart, auSidBuf)) {
            foundAuAce = true;
            CHECK((allowed->Mask & FILE_GENERIC_READ) == FILE_GENERIC_READ);
            CHECK((allowed->Mask & (FILE_WRITE_DATA | FILE_APPEND_DATA | GENERIC_WRITE | GENERIC_ALL)) == 0);
          } else if (EqualSid(&allowed->SidStart, iuSidBuf)) {
            foundIuAce = true;
            CHECK((allowed->Mask & (FILE_GENERIC_READ | FILE_GENERIC_WRITE)) ==
                  (FILE_GENERIC_READ | FILE_GENERIC_WRITE));
          }
        }
      }
    }
    LocalFree(sd);
    CHECK(foundAuAce);
    CHECK(foundIuAce);

    std::vector<uint8_t> payload(nv12Bytes);
    for (size_t i = 0; i < payload.size(); ++i) {
      payload[i] = static_cast<uint8_t>((i * 7 + 13) & 0xFF);
    }

    writer.SetTransform(true, 90);
    writer.Publish(payload.data(), payload.size(), 123456789ULL, FrameState::kLive);

    FrameReader reader;
    CHECK(reader.Open(path));
    CHECK(!reader.IsStale());
    CHECK(reader.MappedCapacity() >= nv12Bytes);

    const FrameReader::Snapshot peeked = reader.Peek();
    CHECK(peeked.width == kWidth);
    CHECK(peeked.height == kHeight);
    CHECK(peeked.ptsUs == 123456789ULL);
    CHECK(peeked.frameIndex == 1);
    CHECK(peeked.state == FrameState::kLive);
    CHECK(peeked.mirror == true);
    CHECK(peeked.rotation == 90);

    std::vector<uint8_t> out;
    FrameReader::Snapshot snap;
    CHECK(reader.Read(&out, &snap));
    CHECK(out == payload);
    CHECK(snap.width == kWidth);
    CHECK(snap.height == kHeight);
    CHECK(snap.ptsUs == 123456789ULL);
    CHECK(snap.frameIndex == 1);
    CHECK(snap.state == FrameState::kLive);
    CHECK(snap.mirror == true);
    CHECK(snap.rotation == 90);

    // Concurrent writer + reader stress test: every read frame must have uniform fill byte.
    std::atomic<bool> done{false};
    std::atomic<bool> tornRead{false};
    std::thread readerThread([&]() {
      FrameReader concurrentReader;
      if (!concurrentReader.Open(path)) {
        tornRead.store(true);
        return;
      }
      std::vector<uint8_t> buf;
      FrameReader::Snapshot s;
      while (!done.load(std::memory_order_relaxed)) {
        if (concurrentReader.Read(&buf, &s)) {
          if (buf.size() != nv12Bytes) {
            tornRead.store(true);
            break;
          }
          const uint8_t expected = buf[0];
          for (uint8_t b : buf) {
            if (b != expected) {
              tornRead.store(true);
              break;
            }
          }
        }
      }
    });

    for (uint32_t i = 0; i < 400; ++i) {
      std::fill(payload.begin(), payload.end(), static_cast<uint8_t>(i & 0xFF));
      writer.Publish(payload.data(), payload.size(), 200000ULL + i * 16667ULL,
                     FrameState::kLive);
    }
    done.store(true, std::memory_order_relaxed);
    readerThread.join();
    CHECK(!tornRead.load());
  }

  DeleteFileW(path.c_str());
  return true;
}

bool TestStalenessFallback3000Ms() {
  StalenessTracker tracker(3000);

  // Initial non-live state.
  CHECK(!tracker.Update(false, 0, 0, 1000));
  CHECK(!tracker.IsStale());

  // First live frame arrives at t = 1000.
  CHECK(tracker.Update(true, 10, 50000, 1000));
  CHECK(!tracker.IsStale());

  // Frozen at same frameIndex & ptsUs for 2999 ms -> still within 3000 ms grace hold.
  CHECK(tracker.Update(true, 10, 50000, 3999));
  CHECK(!tracker.IsStale());

  // At exactly +3000 ms with no progression -> flips to stale.
  CHECK(!tracker.Update(true, 10, 50000, 4000));
  CHECK(tracker.IsStale());

  // Remains stale until progression occurs.
  CHECK(!tracker.Update(true, 10, 50000, 5500));
  CHECK(tracker.IsStale());

  // Producer restarts and writes frameIndex=1 (smaller than 10) -> recovers immediately.
  CHECK(tracker.Update(true, 1, 1000, 5600));
  CHECK(!tracker.IsStale());

  // PTS progression alone also refreshes the timer.
  CHECK(tracker.Update(true, 1, 17667, 8599));
  CHECK(!tracker.IsStale());
  CHECK(tracker.Update(true, 1, 17667, 11598));
  CHECK(!tracker.IsStale());
  CHECK(!tracker.Update(true, 1, 17667, 11599));
  CHECK(tracker.IsStale());

  // Non-live state clears staleness flag.
  CHECK(!tracker.Update(false, 0, 0, 12000));
  CHECK(!tracker.IsStale());

  // Disconnected placeholder generator produces expected NV12 size.
  std::vector<uint8_t> placeholder;
  phonecam::vcam::GenerateDisconnectedNV12(320, 180, &placeholder);
  CHECK(placeholder.size() == Nv12Size(320, 180));
  return true;
}

}  // namespace

int main() {
  if (!TestFrameHeaderLayout()) return 1;
  if (!TestFrameReaderSeqlockAndSddl()) return 1;
  if (!TestStalenessFallback3000Ms()) return 1;
  std::printf("All PhoneCam native tests passed.\n");
  return 0;
}
