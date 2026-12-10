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
#include <string>

#pragma warning(push)
#pragma warning(disable : 4100)
#include "PluginInterface.h"
#pragma warning(pop)

namespace {

constexpr wchar_t kMappingName[] = L"Local\\zen2top-traffic-monitor-v1";
constexpr uint32_t kShmMagic = 0x5A32544Du; // "Z2TM"
constexpr uint32_t kShmVersion = 1u;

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
};

static_assert(sizeof(SharedTelemetry) == 224, "SharedTelemetry size must match Rust ABI");
static_assert(offsetof(SharedTelemetry, seq) == 8, "seq offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, heartbeat_ms) == 24, "heartbeat_ms offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, ipc) == 32, "ipc offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, cpi_br) == 136, "cpi_br offset must match Rust ABI");
static_assert(offsetof(SharedTelemetry, observed_fps) == 216, "observed_fps offset must match Rust ABI");

inline bool IsValidMetric(double v) {
    return std::isfinite(v) && v >= 0.0;
}

class SharedMemoryReader {
public:
    ~SharedMemoryReader() { Close(); }

    bool Read(SharedTelemetry& out) {
        if (!EnsureOpen()) {
            return false;
        }
        for (int attempt = 0; attempt < 4; ++attempt) {
            const uint32_t s1 = *reinterpret_cast<const volatile uint32_t*>(&view_->seq);
            MemoryBarrier();
            if ((s1 & 1u) != 0u) {
                continue;
            }
            SharedTelemetry copy{};
            std::memcpy(&copy, view_, sizeof(copy));
            MemoryBarrier();
            const uint32_t s2 = *reinterpret_cast<const volatile uint32_t*>(&view_->seq);
            if (s1 != s2) {
                continue;
            }
            if (copy.magic != kShmMagic || copy.version != kShmVersion) {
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
        mapping_ = OpenFileMappingW(FILE_MAP_READ, FALSE, kMappingName);
        if (mapping_ == nullptr) {
            return false;
        }
        view_ = static_cast<const SharedTelemetry*>(
            MapViewOfFile(mapping_, FILE_MAP_READ, 0, 0, sizeof(SharedTelemetry)));
        if (view_ == nullptr) {
            CloseHandle(mapping_);
            mapping_ = nullptr;
            return false;
        }
        return true;
    }

    HANDLE mapping_{nullptr};
    const SharedTelemetry* view_{nullptr};
};

struct StallTier {
    double value;
    COLORREF color;
    int group; // 0=BR, 1=TLB, 2=FETCH, 3=DATA
};

// Matches zen2top_boxed_overlay.ovl stall stack colors exactly.
constexpr COLORREF kColorBr = RGB(0xAE, 0x88, 0xDF);
constexpr COLORREF kColorItlb = RGB(0x32, 0xC9, 0xB6);
constexpr COLORREF kColorDtlb = RGB(0xA8, 0xD6, 0x5B);
constexpr COLORREF kColorL2i = RGB(0x8E, 0xC2, 0xF5);
constexpr COLORREF kColorL2im = RGB(0xF5, 0xCC, 0x80);
constexpr COLORREF kColorL2d = RGB(0x42, 0x84, 0xCC);
constexpr COLORREF kColorL3d = RGB(0xD9, 0x97, 0x3E);
constexpr COLORREF kColorDram = RGB(0xE0, 0x64, 0x64);

class StallStackItem final : public IPluginItem {
public:
    void Update(const SharedTelemetry* data) {
        if (data == nullptr) {
            has_data_ = false;
            partial_ = false;
            tiers_ = {};
            return;
        }
        tiers_[0] = {IsValidMetric(data->cpi_br) ? data->cpi_br : 0.0, kColorBr, 0};
        tiers_[1] = {IsValidMetric(data->cpi_itlb) ? data->cpi_itlb : 0.0, kColorItlb, 1};
        tiers_[2] = {IsValidMetric(data->cpi_dtlb) ? data->cpi_dtlb : 0.0, kColorDtlb, 1};
        tiers_[3] = {IsValidMetric(data->cpi_l2i) ? data->cpi_l2i : 0.0, kColorL2i, 2};
        tiers_[4] = {IsValidMetric(data->cpi_l2im) ? data->cpi_l2im : 0.0, kColorL2im, 2};
        tiers_[5] = {IsValidMetric(data->cpi_l2d) ? data->cpi_l2d : 0.0, kColorL2d, 3};
        tiers_[6] = {IsValidMetric(data->cpi_l3d) ? data->cpi_l3d : 0.0, kColorL3d, 3};
        tiers_[7] = {IsValidMetric(data->cpi_dram) ? data->cpi_dram : 0.0, kColorDram, 3};

        double sum = 0.0;
        for (const auto& t : tiers_) {
            sum += t.value;
        }
        has_data_ = (sum > 1e-9);
        partial_ = (data->flags & kFlagPartialModel) != 0u;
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
        if (dc == nullptr || w <= 6 || h <= 4) {
            return;
        }

        const int pad_x = 2;
        const int bar_h = std::clamp((h * 58) / 100, 8, std::max(8, h - 4));
        const int bar_top = y + (h - bar_h) / 2;
        const int bar_left = x + pad_x;
        const int bar_right = x + w - pad_x;
        const int bar_bottom = bar_top + bar_h;
        if (bar_right - bar_left < 6) {
            return;
        }

        // Non-black RGB values preserve visibility under color-key transparency.
        const COLORREF border_color = dark_mode ? RGB(92, 98, 114) : RGB(132, 138, 152);
        const COLORREF track_color = dark_mode ? RGB(28, 30, 38) : RGB(218, 222, 232);
        const COLORREF sep_color = dark_mode ? RGB(18, 20, 26) : RGB(184, 190, 202);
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

        // Frame + inner track
        fill_solid(bar_left, bar_top, bar_right, bar_bottom, border_color);
        const int inner_l = bar_left + 1;
        const int inner_t = bar_top + 1;
        const int inner_r = bar_right - 1;
        const int inner_b = bar_bottom - 1;
        const int inner_w = inner_r - inner_l;
        fill_solid(inner_l, inner_t, inner_r, inner_b, track_color);

        if (!has_data_ || inner_w <= 2) {
            const int mid_y = inner_t + (inner_b - inner_t) / 2;
            const int dash_pad = std::max(4, inner_w / 6);
            fill_solid(inner_l + dash_pad, mid_y, inner_r - dash_pad, std::min(inner_b, mid_y + 2), idle_color);
            return;
        }

        double total = 0.0;
        for (const auto& tier : tiers_) {
            total += tier.value;
        }
        if (total <= 1e-9) {
            return;
        }

        double accum = 0.0;
        int prev_x = inner_l;
        int last_group = -1;
        for (size_t i = 0; i < tiers_.size(); ++i) {
            const auto& tier = tiers_[i];
            if (tier.value <= 0.0) {
                continue;
            }
            accum += tier.value;
            int next_x = inner_l + static_cast<int>(std::llround((accum / total) * inner_w));
            next_x = std::clamp(next_x, prev_x, inner_r);
            if (next_x == prev_x && prev_x < inner_r) {
                next_x = prev_x + 1;
            }
            if (last_group != -1 && tier.group != last_group && prev_x > inner_l && prev_x < inner_r) {
                fill_solid(prev_x, inner_t, prev_x + 1, inner_b, sep_color);
                fill_solid(prev_x + 1, inner_t, next_x, inner_b, tier.color);
            } else {
                fill_solid(prev_x, inner_t, next_x, inner_b, tier.color);
            }
            prev_x = next_x;
            last_group = tier.group;
        }

        if (partial_ && inner_w >= 4 && (inner_b - inner_t) >= 4) {
            fill_solid(inner_r - 2, inner_t, inner_r, inner_t + 2, RGB(255, 224, 130));
        }
    }

private:
    bool has_data_{false};
    bool partial_{false};
    std::array<StallTier, 8> tiers_{};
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
              &item_retiring_,
              &item_dram_mpki_,
              &item_l3_lat_,
              &item_eff_ghz_,
              &item_bound_,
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
            item_ipc_.SetUnavailable();
            item_l3_hit_.SetUnavailable();
            item_cpi_.SetUnavailable();
            item_opcache_.SetUnavailable();
            item_l1d_hit_.SetUnavailable();
            item_l2d_hit_.SetUnavailable();
            item_retiring_.SetUnavailable();
            item_dram_mpki_.SetUnavailable();
            item_l3_lat_.SetUnavailable();
            item_eff_ghz_.SetUnavailable();
            item_bound_.SetUnavailable();
            tooltip_ = L"zen2top: inactive (run zen2top --traffic-monitor)";
            return;
        }

        item_stalls_.Update(&data);
        item_ipc_.SetValue(FormatFixed(data.ipc, L"%.2f"));
        item_l3_hit_.SetValue(FormatFixed(data.l3_hit_pct, L"%.1f%%"));
        item_cpi_.SetValue(FormatFixed(data.cpi, L"%.2f"));
        item_opcache_.SetValue(FormatFixed(data.opcache_hit_pct, L"%.0f%%"));
        item_l1d_hit_.SetValue(FormatFixed(data.l1d_hit_pct, L"%.1f%%"));
        item_l2d_hit_.SetValue(FormatFixed(data.l2d_hit_pct, L"%.1f%%"));
        item_retiring_.SetValue(FormatFixed(data.retiring_pct, L"%.0f%%"));
        item_dram_mpki_.SetValue(FormatFixed(data.dram_mpki, L"%.1f"));
        item_l3_lat_.SetValue(FormatFixed(data.l3_lat_ns, L"%.1f"));
        item_eff_ghz_.SetValue(FormatFixed(data.eff_ghz, L"%.2f"));
        item_bound_.SetValue(DominantGroupLabel(data));

        BuildTooltip(data);
    }

    const wchar_t* GetInfo(PluginInfoIndex index) override {
        switch (index) {
            case TMI_NAME:
                return L"zen2top PMU Telemetry";
            case TMI_DESCRIPTION:
                return L"Live AMD Zen 2 PMU stall stack and cache/IPC metrics from zen2top --traffic-monitor.";
            case TMI_AUTHOR:
                return L"zen2top";
            case TMI_COPYRIGHT:
                return L"zen2top";
            case TMI_VERSION:
                return L"1.0.0";
            case TMI_URL:
                return L"https://github.com/ondrejmalik/zenperfcountertui";
            default:
                return L"";
        }
    }

    const wchar_t* GetTooltipInfo() override { return tooltip_.c_str(); }

private:
    void BuildTooltip(const SharedTelemetry& d) {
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
            wchar_t line[160]{};
            std::swprintf(
                line,
                sizeof(line) / sizeof(line[0]),
                L"\r\nStalls: BR %.0f%% | TLB %.0f%% | FETCH %.0f%% | DATA %.0f%% (L2d %.0f%% L3d %.0f%% DRAM %.0f%%)",
                (br / total) * 100.0,
                ((itlb + dtlb) / total) * 100.0,
                ((l2i + l2im) / total) * 100.0,
                ((l2d + l3d + dram) / total) * 100.0,
                (l2d / total) * 100.0,
                (l3d / total) * 100.0,
                (dram / total) * 100.0);
            tip += line;
        }
        tooltip_ = std::move(tip);
    }

    SharedMemoryReader reader_;
    StallStackItem item_stalls_;
    TextMetricItem item_ipc_;
    TextMetricItem item_l3_hit_;
    TextMetricItem item_cpi_;
    TextMetricItem item_opcache_;
    TextMetricItem item_l1d_hit_;
    TextMetricItem item_l2d_hit_;
    TextMetricItem item_retiring_;
    TextMetricItem item_dram_mpki_;
    TextMetricItem item_l3_lat_;
    TextMetricItem item_eff_ghz_;
    TextMetricItem item_bound_;
    std::array<IPluginItem*, 12> items_;
    std::wstring tooltip_{L"zen2top: inactive (run zen2top --traffic-monitor)"};
};

Zen2TopPlugin g_plugin;

} // namespace

extern "C" __declspec(dllexport) ITMPlugin* TMPluginGetInstance() {
    return &g_plugin;
}
