(() => {
  const REPO = "ondrejmalik/zenperfcountertui";
  const RELEASES_PAGE = `https://github.com/${REPO}/releases`;
  const EXPECTED = [
    "zen2top-setup-x64-v3.exe",
    "zen2top-window.exe",
    "zen2top-windows-x64.exe",
    "SHA256SUMS",
    "BUILD_INFO.txt",
  ];

  // Accessible preview tabs (GUI / TUI / RTSS)
  const tabs = Array.from(document.querySelectorAll(".preview-tab"));
  function activateTab(selected, focus = false) {
    for (const tab of tabs) {
      const isSelected = tab === selected;
      tab.setAttribute("aria-selected", String(isSelected));
      tab.tabIndex = isSelected ? 0 : -1;
      const panelId = tab.getAttribute("aria-controls");
      const panel = panelId ? document.getElementById(panelId) : null;
      if (panel) panel.hidden = !isSelected;
    }
    if (focus) selected.focus();
  }
  for (const [idx, tab] of tabs.entries()) {
    tab.addEventListener("click", () => activateTab(tab));
    tab.addEventListener("keydown", (event) => {
      if (event.key === "ArrowRight") {
        event.preventDefault();
        activateTab(tabs[(idx + 1) % tabs.length], true);
      } else if (event.key === "ArrowLeft") {
        event.preventDefault();
        activateTab(tabs[(idx - 1 + tabs.length) % tabs.length], true);
      }
    });
  }

  // Release discovery (only enable direct download URLs verified by GitHub API)
  const pill = document.getElementById("release-pill");
  const releaseLabel = document.getElementById("release-label");
  const statusEl = document.getElementById("download-status");

  function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes < 0) return "—";
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${bytes} B`;
  }

  function applyPending(message) {
    if (pill) pill.setAttribute("data-ready", "false");
    if (releaseLabel) releaseLabel.textContent = "Release pending publication";
    if (statusEl) statusEl.textContent = message;
    for (const name of EXPECTED) {
      const link = document.querySelector(`[data-asset="${name}"]`);
      if (link) {
        link.href = RELEASES_PAGE;
        link.setAttribute("aria-disabled", "true");
        link.title = "No published release asset found yet — opens GitHub Releases";
      }
    }
  }

  async function fetchRelease() {
    const headers = { Accept: "application/vnd.github+json" };
    const latest = await fetch(`https://api.github.com/repos/${REPO}/releases/latest`, { headers });
    if (latest.ok) return latest.json();
    const list = await fetch(`https://api.github.com/repos/${REPO}/releases?per_page=1`, { headers });
    if (!list.ok) return null;
    const items = await list.json();
    return Array.isArray(items) && items.length > 0 ? items[0] : null;
  }

  async function hydrateDownloads() {
    try {
      const release = await fetchRelease();
      if (!release || !Array.isArray(release.assets) || release.assets.length === 0) {
        applyPending("No published GitHub Release assets are available yet. Check GitHub Releases or build from source.");
        return;
      }
      const byName = new Map(release.assets.map((asset) => [asset.name, asset]));
      let verifiedCount = 0;
      for (const name of EXPECTED) {
        const asset = byName.get(name);
        const link = document.querySelector(`[data-asset="${name}"]`);
        const sizeCell = document.querySelector(`[data-size-for="${name}"]`);
        if (asset && typeof asset.browser_download_url === "string" && asset.browser_download_url.startsWith("https://")) {
          verifiedCount += 1;
          if (link) {
            link.href = asset.browser_download_url;
            link.removeAttribute("aria-disabled");
            link.title = `Download ${name} from ${release.tag_name}`;
          }
          if (sizeCell) sizeCell.textContent = formatBytes(asset.size);
        } else if (link) {
          link.href = release.html_url || RELEASES_PAGE;
          link.setAttribute("aria-disabled", "true");
        }
      }
      const published = release.published_at ? new Date(release.published_at).toISOString().slice(0, 10) : "";
      if (pill) pill.setAttribute("data-ready", String(verifiedCount > 0));
      if (releaseLabel) {
        const suffix = release.prerelease ? " (pre-release)" : "";
        releaseLabel.textContent = `${release.tag_name}${suffix}${published ? ` · ${published}` : ""}`;
      }
      if (statusEl) {
        statusEl.textContent = `Verified ${verifiedCount}/${EXPECTED.length} direct downloads for ${release.tag_name} on GitHub Releases.`;
      }
    } catch {
      applyPending("Could not query the GitHub Releases API from this browser. Use the links above to open GitHub Releases.");
    }
  }

  hydrateDownloads();
})();
