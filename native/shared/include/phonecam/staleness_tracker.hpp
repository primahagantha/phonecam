/** Local staleness detector for shared-memory virtual camera consumers. */
#pragma once

#include <cstdint>

namespace phonecam::shm {

inline constexpr uint64_t kDefaultStalenessMs = 3000;

/**
 * Tracks whether a live shared-memory stream is making progress (`frameIndex`
 * or `ptsUs` advancing). If the desktop producer crashes abruptly while leaving
 * `FrameState::kLive` in shared memory, this detector holds the last frame for
 * `holdMs` (default 3000 ms) and then flips to stale so the virtual camera
 * switches to the disconnected slate.
 */
class StalenessTracker {
 public:
  explicit StalenessTracker(uint64_t holdMs = kDefaultStalenessMs)
      : holdMs_(holdMs) {}

  void Reset() {
    haveLive_ = false;
    lastFrameIndex_ = 0;
    lastPtsUs_ = 0;
    lastProgressMs_ = 0;
    stale_ = false;
  }

  /**
   * Updates tracking state for the current read.
   * Returns true if the stream is currently live (either progressing or within
   * the `holdMs_` grace window), or false if not live / stalled past `holdMs_`.
   */
  bool Update(bool stateIsLive, uint64_t frameIndex, uint64_t ptsUs, uint64_t nowMs) {
    if (!stateIsLive) {
      Reset();
      return false;
    }

    if (!haveLive_ || frameIndex != lastFrameIndex_ || ptsUs != lastPtsUs_) {
      haveLive_ = true;
      lastFrameIndex_ = frameIndex;
      lastPtsUs_ = ptsUs;
      lastProgressMs_ = nowMs;
      stale_ = false;
      return true;
    }

    if ((nowMs - lastProgressMs_) >= holdMs_) {
      stale_ = true;
      return false;
    }

    return true;
  }

  bool IsStale() const { return stale_; }

 private:
  uint64_t holdMs_;
  bool haveLive_{false};
  uint64_t lastFrameIndex_{0};
  uint64_t lastPtsUs_{0};
  uint64_t lastProgressMs_{0};
  bool stale_{false};
};

}  // namespace phonecam::shm
