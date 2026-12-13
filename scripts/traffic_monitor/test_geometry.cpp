#include "zen2top_tm_plugin.cpp"
#include <cassert>

namespace {
class TestSurface {
public:
    TestSurface() {
        dc = CreateCompatibleDC(nullptr);
        assert(dc != nullptr);
        BITMAPINFO info{};
        info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
        info.bmiHeader.biWidth = 104;
        info.bmiHeader.biHeight = -24;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        void* bits = nullptr;
        bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &bits, nullptr, 0);
        assert(bitmap != nullptr && bits != nullptr);
        old = SelectObject(dc, bitmap);
        assert(old != nullptr && old != HGDI_ERROR);
    }
    ~TestSurface() {
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
    }
    void Draw(IPluginItem& item, bool dark = true) {
        FillSolid(dc, 0, 0, 104, 24, RGB(1, 2, 3));
        item.DrawItem(dc, 0, 0, 104, 24, dark);
        GdiFlush();
        assert(GetPixel(dc, 1, 3) == RGB(1, 2, 3));
        assert(GetPixel(dc, 2, 2) == RGB(1, 2, 3));
        assert(GetPixel(dc, 102, 3) == RGB(1, 2, 3));
        assert(GetPixel(dc, 2, 21) == RGB(1, 2, 3));
        assert(GetPixel(dc, 2, 3) != RGB(1, 2, 3));
        assert(GetPixel(dc, 101, 20) != RGB(1, 2, 3));
    }
    COLORREF Pixel(int x, int y) const { return GetPixel(dc, x, y); }
    bool IsPair(int x, int y, COLORREF a, COLORREF b) const {
        const auto color = Pixel(x, y);
        return color == a || color == b;
    }
private:
    HDC dc{};
    HBITMAP bitmap{};
    HGDIOBJ old{};
};
}

int main() {
    // The host concatenates multiple plugin tooltips; keep ours compact even
    // with all fields available, held samples, and extreme numeric input.
    SharedTelemetry tooltip_data{};
    tooltip_data.ipc = 2.45;
    SlotTelemetry tooltip_slots{};
    tooltip_slots.pressure.frontend_pct = 12.5;
    tooltip_slots.pressure.backend_lower_pct = 23.4;
    tooltip_slots.pressure.backend_upper_pct = 45.6;
    tooltip_slots.retiring_slots_pct = 40;
    tooltip_slots.flush_slots_pct = 5;
    tooltip_slots.undispatched_slots_pct = 55;
    const auto tip = BuildTooltip(tooltip_data, &tooltip_slots.pressure, &tooltip_slots);
    assert(tip.size() <= kTooltipLimit);
    assert(tip.find(L"FE 12.5%") != std::wstring::npos);
    assert(tip.find(L"BE* 23.4%-45.6%") != std::wstring::npos);
    assert(tip.find(L"Fl 5.0%") != std::wstring::npos);
    assert(tip.find(L"U 55.0%") != std::wstring::npos);
    tooltip_slots.pressure.flags = kFlagPmuHeld;
    const auto held_tip = BuildTooltip(tooltip_data, &tooltip_slots.pressure, &tooltip_slots);
    assert(held_tip.find(L"Slots: N/A") != std::wstring::npos);
    assert(held_tip.find(L"Fl 5.0%") == std::wstring::npos);
    assert(held_tip.size() <= kTooltipLimit);
    tooltip_data.ipc = std::numeric_limits<double>::max();
    assert(FormatFixed(tooltip_data.ipc, L"%.2f") == L"N/A");
    assert(BuildTooltip(tooltip_data, nullptr, nullptr).size() <= kTooltipLimit);
    // Exercise the plugin callback too: a live publisher, if present, or
    // the inactive fallback must both obey the host tooltip budget.
    Zen2TopPlugin live_plugin;
    live_plugin.DataRequired();
    const std::wstring live_tip(live_plugin.GetTooltipInfo());
    assert(!live_tip.empty() && live_tip.size() <= kTooltipLimit);
    std::printf("Plugin callback tooltip: %zu characters (%s).\n",
        live_tip.size(), live_tip.find(L"inactive") == std::wstring::npos ? "live" : "inactive");

    TestSurface surface;
    const auto dark_track = RGB(20, 24, 32);
    const auto light_track = RGB(220, 224, 234);
    const double missing = std::numeric_limits<double>::quiet_NaN();
    PipelineStallsItem pipeline;
    SlotTelemetry slot{};
    slot.pressure.frontend_pct = 80;
    slot.pressure.backend_lower_pct = 60;
    slot.pressure.backend_upper_pct = 90;
    slot.pressure.speculation_pct = 90; // Must not appear as a slot share.
    slot.retiring_slots_pct = 40;
    slot.flush_slots_pct = 10;
    slot.undispatched_slots_pct = 50;
    pipeline.Update(&slot.pressure, &slot);
    surface.Draw(pipeline);
    assert(surface.Pixel(8, 5) == kColorFetchL2);
    assert(surface.Pixel(20, 5) == kColorCollisionStripe);
    assert(surface.Pixel(21, 5) == kColorFetchL2);
    assert(surface.IsPair(60, 5, kColorCollision, kColorCollisionStripe));
    assert(surface.Pixel(95, 5) == kColorBackend);
    assert(surface.Pixel(20, 17) == kColorRetiring);
    assert(surface.Pixel(46, 17) == kColorFlush);
    assert(surface.Pixel(80, 17) == dark_track);

    slot.pressure.frontend_pct = 20;
    slot.pressure.backend_lower_pct = 30;
    slot.pressure.backend_upper_pct = 50;
    pipeline.Update(&slot.pressure, &slot);
    surface.Draw(pipeline, false);
    assert(surface.Pixel(40, 5) == light_track);
    assert(surface.IsPair(60, 5, kColorBackendUpper, kColorBackendStripe));
    assert(surface.Pixel(95, 5) == kColorBackend);

    // Measured zero is an empty track; missing/stale is dashed neutral.
    slot.pressure.frontend_pct = 0;
    slot.pressure.backend_lower_pct = 0;
    slot.pressure.backend_upper_pct = 0;
    slot.retiring_slots_pct = 0;
    slot.flush_slots_pct = 0;
    slot.undispatched_slots_pct = 100;
    pipeline.Update(&slot.pressure, &slot);
    surface.Draw(pipeline);
    assert(surface.Pixel(3, 10) == dark_track);
    assert(surface.Pixel(3, 17) == dark_track);
    pipeline.Update(nullptr);
    surface.Draw(pipeline);
    assert(surface.Pixel(3, 10) != dark_track);
    assert(surface.Pixel(3, 17) != dark_track);
    pipeline.Update(&slot.pressure); // v3 fallback must not fabricate a slot budget.
    surface.Draw(pipeline);
    assert(surface.Pixel(3, 10) == dark_track);
    assert(surface.Pixel(3, 17) != dark_track);

    StallStackItem cpi;
    SharedTelemetry data{};
    data.stall_gear_ceiling = 1;
    data.cpi_l2im = .1;
    data.cpi_l2i = .2;
    data.cpi_l2d = .1;
    data.cpi_l3d = .1;
    data.cpi_dram = .1;
    data.cpi_itlb = .1;
    data.cpi_dtlb = .1;
    data.cpi_br = .1;
    data.fetch_ghost_cpi = .45;
    data.data_ghost_cpi = .45;
    cpi.Update(&data);
    surface.Draw(cpi);
    assert(surface.Pixel(8, 5) == kColorFetchL3p);
    assert(surface.Pixel(20, 5) == dark_track);
    assert(surface.IsPair(20, 14, kColorFetchL2, kColorFetchL2Stripe));
    assert(surface.Pixel(95, 5) == kColorDataDr);
    assert(surface.Pixel(75, 5) == dark_track);
    assert(surface.IsPair(75, 14, kColorDataL2, kColorDataL2Stripe));
    assert(surface.Pixel(47, 5) == kColorGhostFetch);
    assert(surface.Pixel(56, 5) == kColorGhostData);
    assert(surface.Pixel(8, 18) == kColorItlb);
    assert(surface.Pixel(18, 18) == kColorDtlb);
    assert(surface.Pixel(95, 18) == kColorBr);

    // Missing tier remains partial, while an all-zero valid sample is empty.
    data.cpi_l2im = missing;
    cpi.Update(&data);
    surface.Draw(cpi);
    assert(surface.Pixel(99, 4) == RGB(255, 224, 130));
    SharedTelemetry zero{};
    zero.stall_gear_ceiling = 1;
    cpi.Update(&zero);
    surface.Draw(cpi);
    assert(surface.Pixel(20, 10) == dark_track);
    assert(surface.Pixel(3, 17) == dark_track);
    cpi.Update(nullptr);
    surface.Draw(cpi);
    assert(surface.Pixel(20, 10) != dark_track);
    std::puts("TrafficMonitor geometry tests passed.");
}
