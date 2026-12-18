// See encode_requests.h. The state and the log lines are shim.cpp's, moved.
#include "encode_requests.h"

#include <atomic>
#include <mutex>

void NovaShimLogExternal(const char* fmt, ...);

namespace nova {

static std::atomic<bool> g_force_idr{false};

// ── The repair queue: every repair decision is made ON THE ENCODE THREAD ──────
//
// Invalidation used to run on whichever thread delivered the client's request
// (the Worker's IPC reader, or control.rs in the monolithic host) while the
// capture thread was encoding. It widened the range to the last encoded frame
// as read AT CALL TIME -- so a frame that was mid-encode in NVENC, not yet
// stamped into that variable, escaped the invalidation and became a reference
// for the "recovery" frame after it. Sunshine queues invalidations onto its
// encode thread for exactly this reason (nvenc_base / video.cpp).
//
// Doing it there also lets the queue throw away a request that is already
// answered. A range that ends before the most recent IDR describes damage that
// IDR repaired -- the client simply had not seen the IDR when it asked. Live
// 2026-10-07, every Xbox session start: the client reported frames 2, 3, 4 one
// at a time, the first report bought an IDR at frame 10, and the next two
// bought IDRs at frames 13 and 16 for losses frame 10 had already healed.
static std::mutex g_repairMutex;
static bool       g_repairPending = false;
static uint64_t   g_repairFirst   = 0;
static uint64_t   g_repairLast    = 0;
// Whether the pending range may be charged as congestion if it falls back to
// an IDR. False only when every request merged into it was a client-side
// queue overflow (an Echo `cause: "overflow"`): that gap says the CLIENT fell
// behind, not the link. Charging it walked a 4K120 Xbox session from 39.5 to
// ~5 Mbps on 2026-10-29 over a healthy LAN.
static bool       g_repairCharged = false;

static std::atomic<uint64_t> g_lastEncodedFrameIndex{0};
// Wire index of the most recent IDR the encoder emitted.
static std::atomic<uint64_t> g_lastIdrFrameIndex{0};
static std::atomic<uint32_t> g_repairIdrFallbacks{0};

void RequestIdr()      { g_force_idr.store(true); }
bool TakeForceIdr()    { return g_force_idr.exchange(false); }
bool ForceIdrPending() { return g_force_idr.load(); }

void QueueRepair(uint64_t first, uint64_t last, bool charge) {
    if (last < first) { const uint64_t t = first; first = last; last = t; }
    std::lock_guard<std::mutex> lk(g_repairMutex);
    if (g_repairPending) {
        if (first < g_repairFirst) g_repairFirst = first;
        if (last  > g_repairLast)  g_repairLast  = last;
        g_repairCharged = g_repairCharged || charge;
    } else {
        g_repairPending = true;
        g_repairFirst   = first;
        g_repairLast    = last;
        g_repairCharged = charge;
    }
}

bool RepairPending() {
    std::lock_guard<std::mutex> lk(g_repairMutex);
    return g_repairPending;
}

bool DrainRepairQueue(bool alreadyIdr, RepairLadder* ladder) {
    uint64_t first, last;
    bool charged;
    {
        std::lock_guard<std::mutex> lk(g_repairMutex);
        if (!g_repairPending) return false;
        g_repairPending = false;
        first   = g_repairFirst;
        last    = g_repairLast;
        charged = g_repairCharged;
    }
    if (alreadyIdr) {
        NovaShimLogExternal("🧩 repair %llu-%llu: this frame is already an IDR — nothing more to do\n",
                            (unsigned long long)first, (unsigned long long)last);
        return false;
    }
    const uint64_t lastIdr = g_lastIdrFrameIndex.load();
    if (lastIdr != 0 && last < lastIdr) {
        NovaShimLogExternal("🧩 repair %llu-%llu ignored — the IDR at frame %llu already replaced those pictures\n",
                            (unsigned long long)first, (unsigned long long)last,
                            (unsigned long long)lastIdr);
        return false;
    }
    if (first < lastIdr) first = lastIdr;

    if (ladder && ladder->RepairWithoutKeyframe(first, last)) return false;
    if (charged) g_repairIdrFallbacks.fetch_add(1);
    return true;
}

uint32_t TakeRepairIdrFallbacks() { return g_repairIdrFallbacks.exchange(0); }

void ClearRepairQueue() {
    std::lock_guard<std::mutex> lk(g_repairMutex);
    g_repairPending = false;
}

uint64_t LastEncodedFrameIndex() { return g_lastEncodedFrameIndex.load(); }
uint64_t LastIdrFrameIndex()     { return g_lastIdrFrameIndex.load(); }

void NoteFrameEncoded(uint64_t frameIndex, bool idr) {
    g_lastEncodedFrameIndex.store(frameIndex);
    if (idr) g_lastIdrFrameIndex.store(frameIndex);
}

void ResetFrameIndices() {
    g_lastEncodedFrameIndex.store(0);
    g_lastIdrFrameIndex.store(0);
}

} // namespace nova
