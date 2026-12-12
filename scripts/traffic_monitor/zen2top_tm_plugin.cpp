#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <cwchar>
#include <limits>
#include <string>

#pragma warning(push)
#pragma warning(disable : 4100)
#include "PluginInterface.h"
#pragma warning(pop)

namespace {

constexpr wchar_t kMappingName[] = L"Local\\zen2top-traffic-monitor-v1";
constexpr wchar_t kPipelineMappingName[] = L"Local\\zen2top-traffic-monitor-v1-pipeline";
constexpr uint32_t kShmMagic = 0x5A32544Du; // "Z2TM"
constexpr uint32_t kShmVersion = 2u;
constexpr uint32_t kPipelineShmVersion = 3u;

constexpr uint32_t kFlagActive = 1u << 0;
constexpr uint32_t kFlagPmuHeld = 1u << 1;
constexpr uint32_t kFlagPartialModel = 1u << 2;

struct SharedTelemetry {
    uint32_t magic;
    uint32_t version;
    uint32_t seq;
    uint32_t flags;
    uint32_t pid;
    uint32_t interval_ms;
    uint64_t heartbeat_ms;
    double ipc;
    double cpi;
    double eff_ghz;
    double retiring_pct;
    double opcache_hit_pct;
    double l1d_hit_pct;
    double l2d_hit_pct;
    double l2i_hit_pct;
    double l3_hit_pct;
    double l3_lat_ns;
    double dram_mpki;
    double branch_miss_mpki;
    double modeled_cpi;
    double cpi_br;
    double cpi_itlb;
    double cpi_dtlb;
    double cpi_l2i;
    double cpi_l2im;
    double cpi_l2d;
    double cpi_l3d;
    double cpi_dram;
    double host_cpu_busy_pct;
    double host_gpu_3d_pct;
    double observed_fps;
    double stall_gear_ceiling;
    double fetch_ghost_cpi;
    double data_ghost_cpi;
};

static_assert(sizeof(SharedTelemetry) == 248, "SharedTelemetry size must match Rust ABI");
static_assert(offsetof(SharedTelemetry, seq) == 8, "seq offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, heartbeat_ms) == 24, "heartbeat_ms offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, ipc) == 32, "ipc offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, cpi_br) == 136, "cpi_br offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, observed_fps) == 216, "observed_fps offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, stall_gear_ceiling) == 224, "stall_gear_ceiling offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, fetch_ghost_cpi) == 232, "fetch_ghost_cpi offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, data_ghost_cpi) == 240, "data_ghost_cpi offset must match Rust ABI");

// Independent extension keeps the existing v2 mapping readable by old DLLs.
struct PipelineTelemetry {
    uint32_t magic;
    uint32_t version;
    uint32_t seq;
    uint32_t flags;
    uint32_t pid;
    uint32_t interval_ms;
    uint64_t heartbeat_ms;
    double frontend_pct;
    double backend_lower_pct;
    double backend_upper_pct;
    double speculation_pct;
};

static_assert(sizeof(PipelineTelemetry) == 64, "PipelineTelemetry size must match Rust ABI");
static_assert(offsetof(PipelineTelemetry, seq) == 8, "pipeline seq offset must match Rust ABI");
static_assert(offsetof(PipelineTelemetry, heartbeat_ms) == 24, "pipeline heartbeat offset must match Rust ABI");
static_assert(offsetof(PipelineTelemetry, frontend_pct) == 32, "frontend offset must match Rust ABI");
static_assert(offsetof(PipelineTelemetry, backend_lower_pct) == 40, "backend lower offset must match Rust ABI");
static_assert(offsetof(PipelineTelemetry, backend_upper_pct) == 48, "backend upper offset must match Rust ABI");
static_assert(offsetof(PipelineTelemetry, speculation_pct) == 56, "speculation offset must match Rust ABI");

inline bool IsValidMetric(double v) {
    return std::isfinite(v) && v >= 0.0;
}

inline bool IsValidPct(double v) {
    return IsValidMetric(v) && v <= 100.0;
}

template<typename Payload>
class SharedMemoryReader {
public:
    SharedMemoryReader(const wchar_t* name, uint32_t version)
        : name_(name), version_(version) {}
    ~SharedMemoryReader() { Close(); }

    bool Read(Payload& out) {
        if (!EnsureOpen()) {
            return false;
        }
        for (int attempt = 0; attempt < 4; ++attempt) {
            const uint32_t s1 = *reinterpret_cast<const volatile uint32_t*>(&view_->seq);
            MemoryBarrier();
            if ((s1 & 1u) != 0u) {
                continue;
            }
            Payload copy{};
            std::memcpy(&copy, view_, sizeof(copy));
            MemoryBarrier();
            const uint32_t s2 = *reinterpret_cast<const volatile uint32_t*>(&view_->seq);
            if (s1 != s2) {
                continue;
            }
            if (copy.magic != kShmMagic || copy.version != version_) {
                Close();
                return false;
            }
            if ((copy.flags & kFlagActive) == 0u) {
                Close();
                return false;
            }
            const uint64_t now = GetTickCount64();
            const uint64_t max_age_ms = std::max<uint64_t>(
                static_cast<uint64_t>(copy.interval_ms) * 6ull,
                8000ull);
            if (now >= copy.heartbeat_ms && (now - copy.heartbeat_ms) > max_age_ms) {
                Close();
                return false;
            }
            out = copy;
            return true;
        }
        return false;
    }

    void Close() {
        if (view_ != nullptr) {
            UnmapViewOfFile(view_);
            view_ = nullptr;
        }
        if (mapping_ != nullptr) {
            CloseHandle(mapping_);
            mapping_ = nullptr;
        }
    }

private:
    bool EnsureOpen() {
        if (view_ != nullptr) {
            return true;
        }
        mapping_ = OpenFileMappingW(FILE_MAP_READ, FALSE, name_);
        if (mapping_ == nullptr) {
            return false;
        }
        view_ = static_cast<const Payload*>(
            MapViewOfFile(mapping_, FILE_MAP_READ, 0, 0, sizeof(Payload)));
        if (view_ == nullptr) {
            CloseHandle(mapping_);
            mapping_ = nullptr;
            return false;
        }
        return true;
    }

    HANDLE mapping_{nullptr};
    const Payload* view_{nullptr};
    const wchar_t* name_;
    uint32_t version_;
};

// Unified Opposing Bookends palette matching TUI Overview and zen2top_boxed_overlay.ovl.
constexpr COLORREF kColorFetchL3p = RGB(0xF0, 0xC4, 0x6C);
constexpr COLORREF kColorFetchL2 = RGB(0x5E, 0xC4, 0xF2);
constexpr COLORREF kColorFetchL2Stripe = RGB(0x16, 0x4E, 0x6E);
constexpr COLORREF kColorDataL2 = RGB(0x7E, 0xE8, 0xB8);
constexpr COLORREF kColorDataL2Stripe = RGB(0x1E, 0x6B, 0x4B);
constexpr COLORREF kColorDataL3 = RGB(0xE0, 0x8C, 0x2E);
constexpr COLORREF kColorDataDr = RGB(0xE0, 0x57, 0x57);
constexpr COLORREF kColorItlb = RGB(0x4F, 0xD1, 0xC5);
constexpr COLORREF kColorDtlb = RGB(0x9A, 0xE6, 0x6E);
constexpr COLORREF kColorBr = RGB(0xB3, 0x88, 0xFF);
constexpr COLORREF kColorGhostFetch = RGB(0xA5, 0xF3, 0xFC);
constexpr COLORREF kColorGhostData = RGB(0xFE, 0xCD, 0xD3);

class StallStackItem final : public IPluginItem {
public:
    void Update(const SharedTelemetry* data) {
        if (data == nullptr) {
            has_data_ = false;
            partial_ = false;
            f_l3p_ = f_l2_ = d_l2_ = d_l3_ = d_dr_ = itlb_ = dtlb_ = br_ = 0.0;
            gear_ceiling_ = 2.5;
            clipped_ = false;
            has_ghost_f_ = has_ghost_d_ = false;
            ghost_f_ = ghost_d_ = 0.0;
            return;
        }
        f_l3p_ = IsValidMetric(data->cpi_l2im) ? data->cpi_l2im : 0.0;
        f_l2_ = IsValidMetric(data->cpi_l2i) ? data->cpi_l2i : 0.0;
        d_l2_ = IsValidMetric(data->cpi_l2d) ? data->cpi_l2d : 0.0;
        d_l3_ = IsValidMetric(data->cpi_l3d) ? data->cpi_l3d : 0.0;
        d_dr_ = IsValidMetric(data->cpi_dram) ? data->cpi_dram : 0.0;
        itlb_ = IsValidMetric(data->cpi_itlb) ? data->cpi_itlb : 0.0;
        dtlb_ = IsValidMetric(data->cpi_dtlb) ? data->cpi_dtlb : 0.0;
        br_ = IsValidMetric(data->cpi_br) ? data->cpi_br : 0.0;

        const double total = f_l3p_ + f_l2_ + d_l2_ + d_l3_ + d_dr_ + itlb_ + dtlb_ + br_;
        has_data_ = (total > 1e-9);
        partial_ = (data->flags & kFlagPartialModel) != 0u;

        const double fetch_cpi = f_l3p_ + f_l2_;
        const double data_cpi = d_l2_ + d_l3_ + d_dr_;
        const double demand = std::max(fetch_cpi + data_cpi, itlb_ + dtlb_ + br_);
        if (IsValidMetric(data->stall_gear_ceiling) && data->stall_gear_ceiling > 0.0) {
            gear_ceiling_ = data->stall_gear_ceiling;
        } else {
            gear_ceiling_ = (demand <= 0.92) ? 1.0 : 2.5;
        }
        clipped_ = has_data_ && (demand > gear_ceiling_);
        has_ghost_f_ = IsValidMetric(data->fetch_ghost_cpi) && data->fetch_ghost_cpi > 0.005;
        ghost_f_ = has_ghost_f_ ? data->fetch_ghost_cpi : 0.0;
        has_ghost_d_ = IsValidMetric(data->data_ghost_cpi) && data->data_ghost_cpi > 0.005;
        ghost_d_ = has_ghost_d_ ? data->data_ghost_cpi : 0.0;
    }

    const wchar_t* GetItemName() const override { return L"zen2top Stall Stack"; }
    const wchar_t* GetItemId() const override { return L"zen2top_stalls"; }
    const wchar_t* GetItemLableText() const override { return L""; }
    const wchar_t* GetItemValueText() const override { return L""; }
    const wchar_t* GetItemValueSampleText() const override { return L""; }
    bool IsCustomDraw() const override { return true; }
    int GetItemWidth() const override { return 104; }

    void DrawItem(void* hDC, int x, int y, int w, int h, bool dark_mode) override {
        HDC dc = static_cast<HDC>(hDC);
        if (dc == nullptr || w <= 6 || h <= 6) {
            return;
        }

        const int pad_x = 2;
        const int bar_h = std::clamp((h * 72) / 100, 12, std::max(12, h - 2));
        const int bar_top = y + (h - bar_h) / 2;
        const int bar_left = x + pad_x;
        const int bar_right = x + w - pad_x;
        const int bar_bottom = bar_top + bar_h;
        if (bar_right - bar_left < 8) {
            return;
        }

        // Gear-encoded 1px outer frame (Emerald = 1.0c fast, Slate = 2.5c default, Rose = clipped).
        COLORREF border_color = dark_mode ? RGB(74, 82, 96) : RGB(126, 134, 148);
        if (has_data_) {
            if (clipped_) {
                border_color = RGB(0xE8, 0x4A, 0x5F);
            } else if (gear_ceiling_ <= 1.0) {
                border_color = RGB(0x2E, 0xA8, 0x7E);
            } else {
                border_color = dark_mode ? RGB(92, 98, 114) : RGB(132, 138, 152);
            }
        }
        // Non-black RGB values preserve visibility under Windows taskbar color-key transparency.
        const COLORREF track_color = dark_mode ? RGB(20, 24, 32) : RGB(220, 224, 234);
        const COLORREF divider_color = dark_mode ? RGB(42, 48, 60) : RGB(178, 184, 198);
        const COLORREF tick_color = dark_mode ? RGB(36, 44, 58) : RGB(196, 202, 214);
        const COLORREF idle_color = dark_mode ? RGB(74, 80, 94) : RGB(166, 172, 184);

        auto fill_solid = [dc](int l, int t, int r, int b, COLORREF color) {
            if (r <= l || b <= t) {
                return;
            }
            RECT rc{l, t, r, b};
            HBRUSH brush = CreateSolidBrush(color);
            if (brush != nullptr) {
                FillRect(dc, &rc, brush);
                DeleteObject(brush);
            }
        };

        // 4px-period 45-degree diagonal hatch (75% bright L2 fill + 25% dark contrast stripe)
        // drawn directly with SetPixelV so it stays bright and crisp at 5-6px taskbar height.
        auto fill_hatched = [dc, &fill_solid](int l, int t, int r, int b, COLORREF fill_color, COLORREF stripe_color) {
            if (r <= l || b <= t) {
                return;
            }
            fill_solid(l, t, r, b, fill_color);
            for (int py = t; py < b; ++py) {
                for (int px = l; px < r; ++px) {
                    if (((px - l) + (py - t)) % 4 == 0) {
                        SetPixelV(dc, px, py, stripe_color);
                    }
                }
            }
        };

        fill_solid(bar_left, bar_top, bar_right, bar_bottom, border_color);
        const int inner_l = bar_left + 1;
        const int inner_t = bar_top + 1;
        const int inner_r = bar_right - 1;
        const int inner_b = bar_bottom - 1;
        const int inner_w = inner_r - inner_l;
        const int inner_h = inner_b - inner_t;
        if (inner_w <= 4 || inner_h <= 4) {
            return;
        }

        // Split into top Main Opposing Bar (~72%) + 1px hairline + bottom Fused Control Rail (2..3px).
        const int ctrl_h = (inner_h >= 9) ? 3 : 2;
        const int main_t = inner_t;
        const int main_b = inner_b - ctrl_h - 1;
        const int main_h = main_b - main_t;
        const int ctrl_t = main_b + 1;
        const int ctrl_b = inner_b;

        fill_solid(inner_l, main_t, inner_r, main_b, track_color);
        fill_solid(inner_l, main_b, inner_r, ctrl_t, divider_color);
        fill_solid(inner_l, ctrl_t, inner_r, ctrl_b, track_color);

        if (!has_data_ || main_h <= 2) {
            const int mid_y = main_t + main_h / 2;
            const int dash_pad = std::max(6, inner_w / 6);
            fill_solid(inner_l + dash_pad, mid_y, inner_r - dash_pad, std::min(main_b, mid_y + 2), idle_color);
            return;
        }

        const double fetch_cpi = f_l3p_ + f_l2_;
        const double data_cpi = d_l2_ + d_l3_ + d_dr_;
        const double tlb_cpi = itlb_ + dtlb_;
        const double demand = std::max(fetch_cpi + data_cpi, tlb_cpi + br_);
        const double span = std::max({gear_ceiling_, demand, 0.01});

        auto to_px = [inner_w, span](double cpi) -> int {
            if (cpi <= 0.0) {
                return 0;
            }
            return std::clamp(static_cast<int>(std::llround((cpi / span) * inner_w)), 0, inner_w);
        };

        // Scale-matched ruler ticks inside the main track (0.25c in 1.0c, 0.5c in 2.5c, 1.0c in 4.0c).
        const double step = (gear_ceiling_ <= 1.0) ? 0.25 : ((gear_ceiling_ <= 2.5) ? 0.5 : 1.0);
        for (double tick_v = step; tick_v < gear_ceiling_ - 0.001; tick_v += step) {
            const int tx = inner_l + to_px(tick_v);
            if (tx > inner_l && tx < inner_r - 1) {
                fill_solid(tx, main_t, tx + 1, main_b, tick_color);
            }
        }

        // Opposing main bar widths guaranteed not to overlap.
        int w_fetch = to_px(fetch_cpi);
        int w_data = to_px(data_cpi);
        if (w_fetch + w_data > inner_w) {
            const double sum = std::max(fetch_cpi + data_cpi, 1e-9);
            w_fetch = std::clamp(static_cast<int>(std::llround((fetch_cpi / sum) * inner_w)), 0, inner_w);
            w_data = inner_w - w_fetch;
        }
        const int w_f_l3p = std::min(to_px(f_l3p_), w_fetch);
        const int w_f_l2 = w_fetch - w_f_l3p;

        const int w_d_dr = std::min(to_px(d_dr_), w_data);
        const int w_d_l3 = std::min(to_px(d_l3_), w_data - w_d_dr);
        const int w_d_l2 = w_data - w_d_dr - w_d_l3;

        const int spill_h = std::clamp((main_h * 58) / 100, 4, main_h);
        const int half_t = main_b - spill_h;

        // Left-anchored FETCH: Gold L3+ full height on outer left wall, Cyan L2 half-height hatched inner.
        fill_solid(inner_l, main_t, inner_l + w_f_l3p, main_b, kColorFetchL3p);
        fill_hatched(inner_l + w_f_l3p, half_t, inner_l + w_f_l3p + w_f_l2, main_b, kColorFetchL2, kColorFetchL2Stripe);

        // Right-anchored DATA: Rose DR outer right wall, Orange L3 mid-right, Peach L2 half-height hatched inner.
        const int dr_l = inner_r - w_d_dr;
        const int l3_l = dr_l - w_d_l3;
        const int dl2_l = l3_l - w_d_l2;
        fill_solid(dr_l, main_t, inner_r, main_b, kColorDataDr);
        fill_solid(l3_l, main_t, dr_l, main_b, kColorDataL3);
        fill_hatched(dl2_l, half_t, l3_l, main_b, kColorDataL2, kColorDataL2Stripe);

        // 5-second rolling-average Ghost Ticks (1px vertical cyan/rose markers).
        if (has_ghost_f_) {
            const int gx = std::clamp(inner_l + to_px(ghost_f_), inner_l, inner_r - 1);
            fill_solid(gx, main_t, gx + 1, main_b, kColorGhostFetch);
        }
        if (has_ghost_d_) {
            const int gx = std::clamp(inner_r - 1 - to_px(ghost_d_), inner_l, inner_r - 1);
            fill_solid(gx, main_t, gx + 1, main_b, kColorGhostData);
        }

        // Bottom Fused Control Rail: TLB (iTLB + dTLB) left -> | <- BR right on the same CPI span.
        int w_itlb = to_px(itlb_);
        int w_dtlb = to_px(dtlb_);
        int w_br = to_px(br_);
        if (w_itlb + w_dtlb + w_br > inner_w) {
            const double sum = std::max(tlb_cpi + br_, 1e-9);
            const int w_tlb = std::clamp(static_cast<int>(std::llround((tlb_cpi / sum) * inner_w)), 0, inner_w);
            w_itlb = std::min(w_itlb, w_tlb);
            w_dtlb = w_tlb - w_itlb;
            w_br = inner_w - w_tlb;
        }
        fill_solid(inner_l, ctrl_t, inner_l + w_itlb, ctrl_b, kColorItlb);
        fill_solid(inner_l + w_itlb, ctrl_t, inner_l + w_itlb + w_dtlb, ctrl_b, kColorDtlb);
        fill_solid(inner_r - w_br, ctrl_t, inner_r, ctrl_b, kColorBr);

        if (partial_ && inner_w >= 6 && main_h >= 4) {
            fill_solid(inner_r - 2, main_t, inner_r, main_t + 2, RGB(255, 224, 130));
        }
    }

private:
    bool has_data_{false};
    bool partial_{false};
    double f_l3p_{0.0};
    double f_l2_{0.0};
    double d_l2_{0.0};
    double d_l3_{0.0};
    double d_dr_{0.0};
    double itlb_{0.0};
    double dtlb_{0.0};
    double br_{0.0};
    double gear_ceiling_{2.5};
    bool clipped_{false};
    bool has_ghost_f_{false};
    bool has_ghost_d_{false};
    double ghost_f_{0.0};
    double ghost_d_{0.0};
};

class PipelineStallsItem final : public IPluginItem {
public:
    void Update(const PipelineTelemetry* data) {
        const double missing = std::numeric_limits<double>::quiet_NaN();
        frontend_ = lower_ = upper_ = speculation_ = missing;
        if (data != nullptr && (data->flags & kFlagPmuHeld) == 0u) {
            frontend_ = data->frontend_pct;
            lower_ = data->backend_lower_pct;
            if (IsValidPct(lower_) && IsValidPct(data->backend_upper_pct)
                && data->backend_upper_pct >= lower_) {
                upper_ = data->backend_upper_pct;
            }
            speculation_ = data->speculation_pct;
        }
    }

    const wchar_t* GetItemName() const override { return L"zen2top Pipeline Stalls (FE / partial BE proxy)"; }
    const wchar_t* GetItemId() const override { return L"zen2top_pipeline_stalls"; }
    const wchar_t* GetItemLableText() const override { return L""; }
    const wchar_t* GetItemValueText() const override { return L""; }
    const wchar_t* GetItemValueSampleText() const override { return L""; }
    bool IsCustomDraw() const override { return true; }
    int GetItemWidth() const override { return 104; }

    void DrawItem(void* hDC, int x, int y, int w, int h, bool dark_mode) override {
        HDC dc = static_cast<HDC>(hDC);
        if (dc == nullptr || w < 12 || h < 9) {
            return;
        }
        const int bar_h = std::min(h - 2, std::max(9, h * 72 / 100));
        const int left = x + 2;
        const int right = x + w - 2;
        const int top = y + (h - bar_h) / 2;
        const int bottom = top + bar_h;
        const COLORREF border = dark_mode ? RGB(92, 98, 114) : RGB(132, 138, 152);
        const COLORREF track = dark_mode ? RGB(29, 34, 43) : RGB(222, 226, 232);
        const COLORREF unavailable = dark_mode ? RGB(112, 120, 136) : RGB(128, 136, 152);
        const COLORREF frontend_color = kColorFetchL2;
        const COLORREF backend_color = kColorDataL3;
        const COLORREF speculation_color = kColorBr;
        auto fill = [dc](int l, int t, int r, int b, COLORREF color) {
            if (r <= l || b <= t) {
                return;
            }
            RECT rc{l, t, r, b};
            HBRUSH brush = CreateSolidBrush(color);
            if (brush != nullptr) {
                FillRect(dc, &rc, brush);
                DeleteObject(brush);
            }
        };
        fill(left, top, right, bottom, border);
        const int l = left + 1;
        const int r = right - 1;
        const int width = r - l;
        const int inner_top = top + 1;
        const int inner_bottom = bottom - 1;
        // FE and observed BE resource stalls each have an independent 0..100% rail.
        // The shaded extension bounds only the observed AE/AF union, not complete BE.
        const int spec_h = std::max(1, (inner_bottom - inner_top) / 5);
        const int spec_top = inner_bottom - spec_h;
        const int fe_bottom = inner_top + (spec_top - inner_top - 2) / 2;
        const int be_top = fe_bottom + 1;
        const int be_bottom = spec_top - 1;
        auto pixels = [width](double pct) {
            return std::clamp(static_cast<int>(std::llround(pct * width / 100.0)), 0, width);
        };
        auto rail = [&](int t, int b, double pct, double upper, COLORREF color) {
            fill(l, t, r, b, track);
            if (!IsValidPct(pct)) {
                // Dashed neutral rail distinguishes missing/stale from measured zero.
                for (int px = l + 1; px < r; px += 5) {
                    fill(px, t, std::min(px + 2, r), b, unavailable);
                }
                return;
            }
            const int solid = pixels(pct);
            if (IsValidPct(upper) && upper >= pct) {
                const int limit = pixels(upper);
                for (int px = l + solid; px < l + limit; px += 2) {
                    fill(px, t, px + 1, b, color);
                }
            }
            fill(l, t, l + solid, b, color);
        };
        const double missing = std::numeric_limits<double>::quiet_NaN();
        rail(inner_top, fe_bottom, frontend_, missing, frontend_color);
        rail(be_top, be_bottom, lower_, upper_, backend_color);
        rail(spec_top, inner_bottom, speculation_, missing, speculation_color);
    }

private:
    double frontend_{std::numeric_limits<double>::quiet_NaN()};
    double lower_{std::numeric_limits<double>::quiet_NaN()};
    double upper_{std::numeric_limits<double>::quiet_NaN()};
    double speculation_{std::numeric_limits<double>::quiet_NaN()};
};

class TextMetricItem final : public IPluginItem {
public:
    TextMetricItem(const wchar_t* name, const wchar_t* id, const wchar_t* label, const wchar_t* sample)
        : name_(name), id_(id), label_(label), sample_(sample), value_(L"--") {}

    void SetValue(const std::wstring& v) { value_ = v; }
    void SetUnavailable() { value_ = L"--"; }

    const wchar_t* GetItemName() const override { return name_; }
    const wchar_t* GetItemId() const override { return id_; }
    const wchar_t* GetItemLableText() const override { return label_; }
    const wchar_t* GetItemValueText() const override { return value_.c_str(); }
    const wchar_t* GetItemValueSampleText() const override { return sample_; }

private:
    const wchar_t* name_;
    const wchar_t* id_;
    const wchar_t* label_;
    const wchar_t* sample_;
    std::wstring value_;
};

std::wstring FormatFixed(double value, const wchar_t* fmt) {
    if (!IsValidMetric(value)) {
        return L"--";
    }
    wchar_t buf[64]{};
    std::swprintf(buf, sizeof(buf) / sizeof(buf[0]), fmt, value);
    return buf;
}

std::wstring DominantGroupLabel(const SharedTelemetry& d) {
    const double br = IsValidMetric(d.cpi_br) ? d.cpi_br : 0.0;
    const double tlb = (IsValidMetric(d.cpi_itlb) ? d.cpi_itlb : 0.0)
        + (IsValidMetric(d.cpi_dtlb) ? d.cpi_dtlb : 0.0);
    const double fetch = (IsValidMetric(d.cpi_l2i) ? d.cpi_l2i : 0.0)
        + (IsValidMetric(d.cpi_l2im) ? d.cpi_l2im : 0.0);
    const double data = (IsValidMetric(d.cpi_l2d) ? d.cpi_l2d : 0.0)
        + (IsValidMetric(d.cpi_l3d) ? d.cpi_l3d : 0.0)
        + (IsValidMetric(d.cpi_dram) ? d.cpi_dram : 0.0);
    const double total = br + tlb + fetch + data;
    if (total <= 1e-9) {
        return L"--";
    }
    struct Entry {
        const wchar_t* label;
        double val;
    };
    const Entry entries[4] = {
        {L"DATA", data},
        {L"FETCH", fetch},
        {L"BR", br},
        {L"TLB", tlb},
    };
    const Entry* best = &entries[0];
    for (int i = 1; i < 4; ++i) {
        if (entries[i].val > best->val) {
            best = &entries[i];
        }
    }
    return best->label;
}

class Zen2TopPlugin final : public ITMPlugin {
public:
    Zen2TopPlugin()
        : item_ipc_(L"zen2top IPC", L"zen2top_ipc", L"IPC ", L"0.00"),
          item_l3_hit_(L"zen2top L3 Hit %", L"zen2top_l3_hit", L"L3 ", L"100.0%"),
          item_cpi_(L"zen2top CPI", L"zen2top_cpi", L"CPI ", L"0.00"),
          item_opcache_(L"zen2top OpCache Hit %", L"zen2top_opcache", L"OpC ", L"100%"),
          item_l1d_hit_(L"zen2top L1D Hit %", L"zen2top_l1d_hit", L"L1D ", L"100.0%"),
          item_l2d_hit_(L"zen2top L2D Hit %", L"zen2top_l2d_hit", L"L2D ", L"100.0%"),
          item_l2i_hit_(L"zen2top L2I Hit %", L"zen2top_l2i_hit", L"L2I ", L"100.0%"),
          item_retiring_(L"zen2top Retiring %", L"zen2top_retiring", L"Ret ", L"100%"),
          item_dram_mpki_(L"zen2top DRAM MPKI", L"zen2top_dram_mpki", L"DRAM ", L"00.0"),
          item_l3_lat_(L"zen2top L3 Latency (ns)", L"zen2top_l3_lat", L"L3ns ", L"00.0"),
          item_eff_ghz_(L"zen2top Effective GHz", L"zen2top_eff_ghz", L"GHz ", L"0.00"),
          item_bound_(L"zen2top Top Stall Group", L"zen2top_bound", L"Bnd ", L"FETCH"),
          items_{
              &item_stalls_,
              &item_ipc_,
              &item_l3_hit_,
              &item_cpi_,
              &item_opcache_,
              &item_l1d_hit_,
              &item_l2d_hit_,
              &item_l2i_hit_,
              &item_retiring_,
              &item_dram_mpki_,
              &item_l3_lat_,
              &item_eff_ghz_,
              &item_bound_,
              &item_pipeline_,
          } {}

    IPluginItem* GetItem(int index) override {
        if (index >= 0 && index < static_cast<int>(items_.size())) {
            return items_[static_cast<size_t>(index)];
        }
        return nullptr;
    }

    void DataRequired() override {
        SharedTelemetry data{};
        if (!reader_.Read(data)) {
            item_stalls_.Update(nullptr);
            pipeline_reader_.Close();
            item_pipeline_.Update(nullptr);
            item_ipc_.SetUnavailable();
            item_l3_hit_.SetUnavailable();
            item_cpi_.SetUnavailable();
            item_opcache_.SetUnavailable();
            item_l1d_hit_.SetUnavailable();
            item_l2d_hit_.SetUnavailable();
            item_l2i_hit_.SetUnavailable();
            item_retiring_.SetUnavailable();
            item_dram_mpki_.SetUnavailable();
            item_l3_lat_.SetUnavailable();
            item_eff_ghz_.SetUnavailable();
            item_bound_.SetUnavailable();
            tooltip_ = L"zen2top: inactive (run zen2top --traffic-monitor)";
            return;
        }

        item_stalls_.Update(&data);
        PipelineTelemetry pipeline{};
        // Ignore an extension from an old producer when the legacy mapping has
        // been restarted or replaced by an older executable.
        const bool has_pipeline = pipeline_reader_.Read(pipeline) && pipeline.pid == data.pid;
        item_pipeline_.Update(has_pipeline ? &pipeline : nullptr);
        item_ipc_.SetValue(FormatFixed(data.ipc, L"%.2f"));
        item_l3_hit_.SetValue(FormatFixed(data.l3_hit_pct, L"%.1f%%"));
        item_cpi_.SetValue(FormatFixed(data.cpi, L"%.2f"));
        item_opcache_.SetValue(FormatFixed(data.opcache_hit_pct, L"%.0f%%"));
        item_l1d_hit_.SetValue(FormatFixed(data.l1d_hit_pct, L"%.1f%%"));
        item_l2d_hit_.SetValue(FormatFixed(data.l2d_hit_pct, L"%.1f%%"));
        item_l2i_hit_.SetValue(FormatFixed(data.l2i_hit_pct, L"%.1f%%"));
        item_retiring_.SetValue(FormatFixed(data.retiring_pct, L"%.0f%%"));
        item_dram_mpki_.SetValue(FormatFixed(data.dram_mpki, L"%.1f"));
        item_l3_lat_.SetValue(FormatFixed(data.l3_lat_ns, L"%.1f"));
        item_eff_ghz_.SetValue(FormatFixed(data.eff_ghz, L"%.2f"));
        item_bound_.SetValue(DominantGroupLabel(data));

        BuildTooltip(data, has_pipeline ? &pipeline : nullptr);
    }

    const wchar_t* GetInfo(PluginInfoIndex index) override {
        switch (index) {
            case TMI_NAME:
                return L"zen2top PMU Telemetry";
            case TMI_DESCRIPTION:
                return L"Live AMD Zen 2 PMU stall stack, pipeline pressure proxy and cache/IPC metrics from zen2top --traffic-monitor.";
            case TMI_AUTHOR:
                return L"zen2top";
            case TMI_COPYRIGHT:
                return L"zen2top";
            case TMI_VERSION:
                return L"1.1.0";
            case TMI_URL:
                return L"https://github.com/ondrejmalik/zenperfcountertui";
            default:
                return L"";
        }
    }

    const wchar_t* GetTooltipInfo() override { return tooltip_.c_str(); }

private:
    void BuildTooltip(const SharedTelemetry& d, const PipelineTelemetry* pipeline) {
        std::wstring tip = L"zen2top PMU";
        if ((d.flags & kFlagPmuHeld) != 0u) {
            tip += L" [held]";
        }
        if ((d.flags & kFlagPartialModel) != 0u) {
            tip += L" [partial]";
        }
        tip += L"\r\nIPC: " + FormatFixed(d.ipc, L"%.2f")
            + L"  CPI: " + FormatFixed(d.cpi, L"%.2f")
            + L"  GHz: " + FormatFixed(d.eff_ghz, L"%.2f")
            + L"  Ret: " + FormatFixed(d.retiring_pct, L"%.0f%%");
        tip += L"\r\nL1D: " + FormatFixed(d.l1d_hit_pct, L"%.1f%%")
            + L"  L2D: " + FormatFixed(d.l2d_hit_pct, L"%.1f%%")
            + L"  L3: " + FormatFixed(d.l3_hit_pct, L"%.1f%%")
            + L"  OpC: " + FormatFixed(d.opcache_hit_pct, L"%.0f%%");

        const double br = IsValidMetric(d.cpi_br) ? d.cpi_br : 0.0;
        const double itlb = IsValidMetric(d.cpi_itlb) ? d.cpi_itlb : 0.0;
        const double dtlb = IsValidMetric(d.cpi_dtlb) ? d.cpi_dtlb : 0.0;
        const double l2i = IsValidMetric(d.cpi_l2i) ? d.cpi_l2i : 0.0;
        const double l2im = IsValidMetric(d.cpi_l2im) ? d.cpi_l2im : 0.0;
        const double l2d = IsValidMetric(d.cpi_l2d) ? d.cpi_l2d : 0.0;
        const double l3d = IsValidMetric(d.cpi_l3d) ? d.cpi_l3d : 0.0;
        const double dram = IsValidMetric(d.cpi_dram) ? d.cpi_dram : 0.0;
        const double total = br + itlb + dtlb + l2i + l2im + l2d + l3d + dram;
        if (total > 1e-9) {
            const double fetch = l2i + l2im;
            const double data = l2d + l3d + dram;
            const double tlb = itlb + dtlb;
            const double demand = std::max(fetch + data, tlb + br);
            const double gear = (IsValidMetric(d.stall_gear_ceiling) && d.stall_gear_ceiling > 0.0)
                ? d.stall_gear_ceiling
                : ((demand <= 0.92) ? 1.0 : 2.5);
            wchar_t line[256]{};
            std::swprintf(
                line,
                sizeof(line) / sizeof(line[0]),
                L"\r\nStalls: %.2fc [%.1fc%ls]"
                L"\r\nFETCH %.2fc (%.0f%%): L3+ %.0f%%  L2 %.0f%%  (L2i Hit %ls)"
                L"\r\nDATA  %.2fc (%.0f%%): L2 %.0f%%  L3 %.0f%%  DR %.0f%%  (L2d Hit %ls)"
                L"\r\nTLB   %.2fc (%.0f%%): i %.0f%%  d %.0f%%  |  BR %.2fc (%.0f%%)",
                total,
                gear,
                (demand > gear) ? L"!" : L"",
                fetch,
                (fetch / total) * 100.0,
                (l2im / total) * 100.0,
                (l2i / total) * 100.0,
                FormatFixed(d.l2i_hit_pct, L"%.0f%%").c_str(),
                data,
                (data / total) * 100.0,
                (l2d / total) * 100.0,
                (l3d / total) * 100.0,
                (dram / total) * 100.0,
                FormatFixed(d.l2d_hit_pct, L"%.0f%%").c_str(),
                tlb,
                (tlb / total) * 100.0,
                (itlb / total) * 100.0,
                (dtlb / total) * 100.0,
                br,
                (br / total) * 100.0);
            tip += line;
        }
        tip += L"\r\nPipeline proxy (independent 0-100% rails):";
        if (pipeline == nullptr || (pipeline->flags & kFlagPmuHeld) != 0u) {
            tip += L"\r\nFE / partial BE / SPEC: unavailable or stale";
        } else {
            tip += L"\r\nFE: " + FormatFixed(pipeline->frontend_pct, L"%.1f%%")
                + L"\r\nPartial BE observed resource stalls: lower " + FormatFixed(pipeline->backend_lower_pct, L"%.1f%%")
                + L"  AE/AF union upper " + FormatFixed(pipeline->backend_upper_pct, L"%.1f%%")
                + L"\r\nBE bounds cover observed AE/AF events only, not complete BE."
                + L"\r\nSPEC proxy: " + FormatFixed(pipeline->speculation_pct, L"%.1f%%");
        }
        tooltip_ = std::move(tip);
    }

    SharedMemoryReader<SharedTelemetry> reader_{kMappingName, kShmVersion};
    SharedMemoryReader<PipelineTelemetry> pipeline_reader_{kPipelineMappingName, kPipelineShmVersion};
    StallStackItem item_stalls_;
    PipelineStallsItem item_pipeline_;
    TextMetricItem item_ipc_;
    TextMetricItem item_l3_hit_;
    TextMetricItem item_cpi_;
    TextMetricItem item_opcache_;
    TextMetricItem item_l1d_hit_;
    TextMetricItem item_l2d_hit_;
    TextMetricItem item_l2i_hit_;
    TextMetricItem item_retiring_;
    TextMetricItem item_dram_mpki_;
    TextMetricItem item_l3_lat_;
    TextMetricItem item_eff_ghz_;
    TextMetricItem item_bound_;
    std::array<IPluginItem*, 14> items_;
    std::wstring tooltip_{L"zen2top: inactive (run zen2top --traffic-monitor)"};
};

Zen2TopPlugin g_plugin;

} // namespace

extern "C" __declspec(dllexport) ITMPlugin* TMPluginGetInstance() {
    return &g_plugin;
}
