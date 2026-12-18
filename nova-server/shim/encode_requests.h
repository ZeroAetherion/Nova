// Keyframe requests and the repair queue, shared by every encoder backend.
//
// Moved out of shim.cpp unchanged (2026-12-17, the NVENC split). The rules are
// the ones the globals there carried:
//
//   * A forced IDR (session start, rebinds, a client's explicit keyframe
//     request, the Master's IDR after a configuration hold) is a flag the
//     next encoded frame consumes.
//   * A client-reported loss is only RECORDED here, from any thread. The
//     encode thread drains it before it builds the frame's picture
//     parameters, when the newest encoded frame is known exactly, and walks
//     the repair ladder there (see DrainRepairQueue). Running the ladder
//     anywhere else let a frame mid-encode escape the invalidation.
//
// Portable C++ (no Windows or D3D11 types): the NVENC session core and the
// Linux build use it as well.
#pragma once

#include <cstdint>

namespace nova {

// The backend's cheap repairs, tried before an IDR. NVENC implements it with
// reference-frame invalidation, then a long-term reference; AMF/QSV have
// neither and pass no ladder, so every repair they drain is an IDR.
class RepairLadder {
public:
    virtual ~RepairLadder() = default;
    // Repair the client's [first, last] loss without a keyframe. True = done
    // (the next frame is the recovery frame); false = an IDR is needed.
    virtual bool RepairWithoutKeyframe(uint64_t first, uint64_t last) = 0;
};

// ── Forced IDR ──────────────────────────────────────────────────────────────
void RequestIdr();          // any thread
bool TakeForceIdr();        // encode thread: consumes the flag
bool ForceIdrPending();     // any thread, read-only

// ── Repair queue ────────────────────────────────────────────────────────────
// Record a client-reported loss. Two requests that land between frames merge
// into one range; `charge` = false for a client-side queue overflow, and a
// merged range is charged if any part of it was.
void QueueRepair(uint64_t first, uint64_t last, bool charge);
bool RepairPending();       // any thread, read-only

// ENCODE THREAD ONLY, before the frame's picture parameters are built.
// Returns true when the repair needs THIS frame to be an IDR.
//   * already an IDR    -- the IDR repairs everything; nothing else to do.
//   * stale             -- the range ends before the most recent IDR, which has
//                          already replaced every picture in it. Dropped.
//   * straddles an IDR  -- nothing before the IDR is in the DPB any more, so
//                          the range is clipped to start at it.
//   * then the ladder (may be null), then an IDR.
bool DrainRepairQueue(bool alreadyIdr, RepairLadder* ladder);

// Repairs that fell all the way through to an IDR since the last call. That
// outcome -- the gap outran every cheap repair -- is the honest congestion
// signal, and only the encode thread knows it.
uint32_t TakeRepairIdrFallbacks();

// A new encoder owes no repairs.
void ClearRepairQueue();

// ── Frame bookkeeping (encode thread writes, anyone reads) ──────────────────
uint64_t LastEncodedFrameIndex();
uint64_t LastIdrFrameIndex();
void     NoteFrameEncoded(uint64_t frameIndex, bool idr);
void     ResetFrameIndices();

} // namespace nova
