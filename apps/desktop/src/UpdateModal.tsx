import { useEffect, useState } from "react";
import type { TranslationKey, TranslationParams } from "./i18n";
import {
  APP_VERSION,
  type AppUpdateDownloadResult,
  type AppUpdateInfo,
  type AppUpdateProgressEvent,
  type AppUpdateTrack,
  type UpdateAvailableBehavior,
  type UpdateSettings,
} from "./types";

export function normalizeVersionString(raw: string | undefined | null): string {
  return (raw || "").trim().replace(/^[vV]+/, "");
}

export function isVersionSkipped(
  latestVersion: string | undefined | null,
  skippedVersion: string | undefined | null,
): boolean {
  const latest = normalizeVersionString(latestVersion);
  const skipped = normalizeVersionString(skippedVersion);
  return Boolean(latest && skipped && latest === skipped);
}

export function shouldTriggerPeriodicUpdateCheck(params: {
  autoCheckEnabled: boolean;
  intervalHours: number;
  lastCheckedAtMs: number | null;
  nowMs: number;
  isChecking: boolean;
}): boolean {
  if (!params.autoCheckEnabled || params.isChecking) return false;
  if (!Number.isFinite(params.intervalHours) || params.intervalHours <= 0) return false;
  const clampedHours = Math.max(1, Math.min(168, params.intervalHours));
  const intervalMs = Math.round(clampedHours * 60 * 60 * 1000);
  if (!params.lastCheckedAtMs || params.lastCheckedAtMs <= 0) return true;
  return params.nowMs - params.lastCheckedAtMs >= intervalMs;
}

export function formatAssetSize(bytes: number | undefined | null): string {
  if (!bytes || !Number.isFinite(bytes) || bytes <= 0) return "";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function resolvePrimaryAutoUpdateUrl(info: AppUpdateInfo | null | undefined): string | null {
  if (!info) return null;
  return info.autoUpdateUrl || info.downloadUrl || null;
}

export function findExpectedSha256ForUrl(
  info: AppUpdateInfo | null | undefined,
  url: string | null | undefined,
): string | null {
  if (!info || !url) return null;
  const directMatch = info.assets?.find((asset) => asset.downloadUrl === url);
  if (directMatch?.digest) return directMatch.digest;
  for (const track of info.tracks ?? []) {
    const trackMatch = track.assets?.find((asset) => asset.downloadUrl === url);
    if (trackMatch?.digest) return trackMatch.digest;
  }
  return null;
}

function parseMajorVersion(raw: string | undefined | null): number | null {
  const normalized = normalizeVersionString(raw);
  if (!normalized) return null;
  const parsed = Number.parseInt(normalized.split(".")[0], 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

function selectUpdateMajorTrack(
  info: AppUpdateInfo | null | undefined,
  targetMajor: number | null | undefined,
): AppUpdateInfo | null {
  if (!info) return null;
  if (!targetMajor || !info.tracks?.length) return info;
  const track = info.tracks.find((item) => item.major === targetMajor);
  if (!track) return info;
  return {
    ...info,
    latestVersion: track.latestVersion,
    hasUpdate: track.hasUpdate,
    releaseUrl: track.releaseUrl,
    releaseName: track.releaseName,
    publishedAt: track.publishedAt,
    notes: track.notes,
    downloadUrl: track.downloadUrl,
    autoUpdateUrl: track.autoUpdateUrl,
    canInPlaceUpdate: track.canInPlaceUpdate,
    assets: track.assets ?? [],
  };
}

export interface UpdateModalProps {
  open: boolean;
  localeCode: string;
  busy: boolean;
  t: (key: TranslationKey, params?: TranslationParams) => string;
  onClose: () => void;
  updateInfo: AppUpdateInfo | null;
  checkingUpdates: boolean;
  onCheckUpdates: () => void;
  updateProgress: AppUpdateProgressEvent | null;
  downloadedUpdate: AppUpdateDownloadResult | null;
  applyOnQuitPath: string | null;
  isDownloadingUpdate: boolean;
  isApplyingUpdate: boolean;
  onCancelDownload: () => void;
  onToggleApplyOnQuit: (filePath?: string | null) => void;
  onAutoUpdateNow: (targetInfo?: AppUpdateInfo) => void;
  onDownloadInstaller: (url?: string, fileName?: string) => void;
  onApplyDownloadedUpdate: (filePath: string, restartApp: boolean) => void;
  onRevealDownloadedUpdate: (filePath: string) => void;
  onOpenExternalUrl: (url: string) => void;
  onCopyUrl: (url: string) => void;
  onSkipVersion: (version: string) => void;
  onUnskipVersion: () => void;
  onRemindLater: () => void;
  settings: UpdateSettings;
  onSettingsChange: (next: UpdateSettings) => void;
}

export function UpdateModal({
  open,
  localeCode,
  busy,
  t,
  onClose,
  updateInfo,
  checkingUpdates,
  onCheckUpdates,
  updateProgress,
  downloadedUpdate,
  applyOnQuitPath,
  isDownloadingUpdate,
  isApplyingUpdate,
  onCancelDownload,
  onToggleApplyOnQuit,
  onAutoUpdateNow,
  onDownloadInstaller,
  onApplyDownloadedUpdate,
  onRevealDownloadedUpdate,
  onOpenExternalUrl,
  onCopyUrl,
  onSkipVersion,
  onUnskipVersion,
  onRemindLater,
  settings,
  onSettingsChange,
}: UpdateModalProps) {
  const [showAllAssets, setShowAllAssets] = useState(false);
  const [selectedMajor, setSelectedMajor] = useState<number | null>(() =>
    parseMajorVersion(updateInfo?.latestVersion || updateInfo?.currentVersion || APP_VERSION),
  );

  useEffect(() => {
    if (!updateInfo) return;
    const tracks = updateInfo.tracks ?? [];
    if (!tracks.length) {
      setSelectedMajor(parseMajorVersion(updateInfo.latestVersion || updateInfo.currentVersion));
      return;
    }
    setSelectedMajor((prev) => {
      if (prev && tracks.some((track) => track.major === prev)) return prev;
      return (
        parseMajorVersion(updateInfo.latestVersion) ??
        parseMajorVersion(updateInfo.currentVersion) ??
        tracks[0].major
      );
    });
  }, [updateInfo]);

  if (!open) return null;

  const activeInfo = selectUpdateMajorTrack(updateInfo, selectedMajor);
  const currentVersion = activeInfo?.currentVersion || APP_VERSION;
  const latestVersion = activeInfo?.latestVersion || currentVersion;
  const currentMajor = parseMajorVersion(currentVersion);
  const activeMajor = parseMajorVersion(latestVersion) ?? currentMajor;
  const isDifferentMajorTrack =
    currentMajor !== null && activeMajor !== null && currentMajor !== activeMajor;
  const hasUpdate = Boolean(activeInfo?.hasUpdate);
  const skipped = isVersionSkipped(latestVersion, settings.skippedUpdateVersion);
  const publishedDate = activeInfo?.publishedAt ? activeInfo.publishedAt.slice(0, 10) : null;
  const lastCheckedTime = activeInfo?.checkedAtMs
    ? new Date(activeInfo.checkedAtMs).toLocaleTimeString(localeCode, {
        hour: "2-digit",
        minute: "2-digit",
      })
    : null;
  const tracks: AppUpdateTrack[] = updateInfo?.tracks ?? [];
  const assets = activeInfo?.assets ?? [];
  const percent = updateProgress?.percent ?? 0;
  const isScheduledOnQuit = Boolean(
    applyOnQuitPath && downloadedUpdate?.filePath && applyOnQuitPath === downloadedUpdate.filePath,
  );

  return (
    <div className="modal-backdrop" onMouseDown={onClose}>
      <section
        className="modal update-modal"
        onMouseDown={(event) => event.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label={t("updates.modalTitle")}
      >
        <div className="section-heading">
          <div className="update-title-row">
            <h2>{t("updates.modalTitle")}</h2>
            {hasUpdate ? (
              <span className="update-pill is-new">
                {t("updates.statusAvailable", { version: latestVersion })}
              </span>
            ) : updateInfo ? (
              <span className="update-pill is-ok">
                {t("updates.statusUpToDate", { version: currentVersion })}
              </span>
            ) : null}
          </div>
          <button className="icon" aria-label={t("history.close")} onClick={onClose}>
            ×
          </button>
        </div>

        <div className="update-body">
          {tracks.length > 1 && (
            <div className="update-card">
              <div className="update-card-head">
                <strong>{t("updates.seriesHeading")}</strong>
                <small>{t("updates.seriesInstalled", { version: currentVersion })}</small>
              </div>
              <div className="update-tracks-grid" role="tablist">
                {tracks.map((track) => {
                  const selected = track.major === activeMajor;
                  return (
                    <button
                      key={track.major}
                      type="button"
                      role="tab"
                      aria-selected={selected}
                      className={`update-track-btn ${selected ? "active" : ""}`}
                      onClick={() => setSelectedMajor(track.major)}
                    >
                      <div className="update-track-top">
                        <strong>
                          {track.channelLabel} · v{track.latestVersion}
                        </strong>
                        <span className="update-track-badges">
                          {track.isCurrentMajor && (
                            <span className="badge">{t("updates.seriesCurrent")}</span>
                          )}
                          {track.isMajorUpgrade && (
                            <span className="update-pill is-new">{t("updates.seriesMajorUpgrade")}</span>
                          )}
                          {track.hasUpdate ? (
                            <span className="update-pill is-ok">{t("updates.seriesHasUpdate")}</span>
                          ) : track.isCurrentMajor ? (
                            <span className="badge">{t("updates.seriesUpToDate")}</span>
                          ) : null}
                        </span>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <div className="update-card">
            <div className="update-version-grid">
              <div className="update-version-box">
                <small>{t("updates.currentVersion")}</small>
                <strong>v{currentVersion}</strong>
              </div>
              <span className="arrow">→</span>
              <div className={`update-version-box ${hasUpdate ? "highlight" : ""}`}>
                <small>{t("updates.latestVersion")}</small>
                <strong>v{latestVersion}</strong>
              </div>
              {publishedDate && (
                <div className="update-version-box">
                  <small>{t("updates.publishedAt")}</small>
                  <span>{publishedDate}</span>
                </div>
              )}
            </div>
            <div className="update-meta-row">
              <small>
                {lastCheckedTime
                  ? t("updates.lastChecked", { time: lastCheckedTime })
                  : t("updates.notCheckedYet")}
              </small>
              <button
                type="button"
                className="secondary"
                disabled={checkingUpdates || isDownloadingUpdate || isApplyingUpdate}
                onClick={onCheckUpdates}
              >
                {checkingUpdates ? t("updates.checking") : t("updates.checkNow")}
              </button>
            </div>
          </div>

          {(isDownloadingUpdate || isApplyingUpdate) && (
            <div className="update-card update-progress-box">
              <div className="update-meta-row">
                <strong>
                  {updateProgress?.phase === "verifying"
                    ? t("updates.verifying")
                    : updateProgress?.phase === "extracting"
                      ? t("updates.extracting")
                      : updateProgress?.phase === "installing" || isApplyingUpdate
                        ? t("updates.installing")
                        : t("updates.downloading", { percent })}
                </strong>
                <span>
                  {updateProgress?.downloadedBytes
                    ? `${formatAssetSize(updateProgress.downloadedBytes)}${
                        updateProgress.totalBytes ? ` / ${formatAssetSize(updateProgress.totalBytes)}` : ""
                      }`
                    : ""}
                </span>
                {isDownloadingUpdate && (
                  <button type="button" className="danger" onClick={onCancelDownload}>
                    {t("updates.cancelDownload")}
                  </button>
                )}
              </div>
              <progress max={100} value={Math.max(4, Math.min(100, percent))} />
            </div>
          )}

          {downloadedUpdate && !isDownloadingUpdate && (
            <div className="update-card update-ready-box">
              <div className="update-ready-head">
                <strong>{t("updates.readyToInstall", { version: latestVersion })}</strong>
                <div className="update-badges">
                  {downloadedUpdate.verified && (
                    <span className="update-pill is-ok">{t("updates.sha256Verified")}</span>
                  )}
                  {isScheduledOnQuit && (
                    <span className="update-pill is-new">{t("updates.scheduledOnQuit")}</span>
                  )}
                </div>
              </div>
              <small className="mono">
                {downloadedUpdate.fileName} ({formatAssetSize(downloadedUpdate.bytes)})
              </small>
              <div className="update-btn-row">
                {downloadedUpdate.canAutoApply && (
                  <button
                    type="button"
                    className="primary"
                    disabled={busy || isApplyingUpdate}
                    onClick={() => onApplyDownloadedUpdate(downloadedUpdate.filePath, true)}
                  >
                    {t("updates.applyAndRestart")}
                  </button>
                )}
                {downloadedUpdate.canAutoApply && (
                  <button
                    type="button"
                    className={isScheduledOnQuit ? "secondary" : ""}
                    disabled={isApplyingUpdate}
                    onClick={() => onToggleApplyOnQuit(downloadedUpdate.filePath)}
                  >
                    {isScheduledOnQuit ? t("updates.cancelApplyOnQuit") : t("updates.applyOnQuit")}
                  </button>
                )}
                {downloadedUpdate.canAutoApply && (
                  <button
                    type="button"
                    disabled={isApplyingUpdate}
                    onClick={() => onApplyDownloadedUpdate(downloadedUpdate.filePath, false)}
                  >
                    {t("updates.openInstaller")}
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => onRevealDownloadedUpdate(downloadedUpdate.filePath)}
                >
                  {t("updates.revealInstaller")}
                </button>
              </div>
            </div>
          )}

          {activeInfo && (hasUpdate || isDifferentMajorTrack) && (
            <div className="update-card">
              <div className="update-btn-row">
                {resolvePrimaryAutoUpdateUrl(activeInfo) && (
                  <button
                    type="button"
                    className="primary"
                    disabled={busy || isDownloadingUpdate || isApplyingUpdate}
                    onClick={() => onAutoUpdateNow(activeInfo)}
                  >
                    {isDownloadingUpdate || isApplyingUpdate
                      ? t("updates.updating")
                      : t("updates.autoUpdateNow")}
                  </button>
                )}
                {(activeInfo.downloadUrl || activeInfo.autoUpdateUrl) && (
                  <button
                    type="button"
                    className="secondary"
                    disabled={isDownloadingUpdate || isApplyingUpdate}
                    onClick={() =>
                      onDownloadInstaller(
                        activeInfo.downloadUrl || activeInfo.autoUpdateUrl || undefined,
                      )
                    }
                  >
                    {t("updates.downloadInstaller")}
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => onOpenExternalUrl(activeInfo.releaseUrl)}
                >
                  {t("updates.openOnGithub")}
                </button>
              </div>
              <div className="update-sub-actions">
                <button
                  type="button"
                  className="ghost"
                  onClick={() => {
                    onRemindLater();
                    onClose();
                  }}
                >
                  {t("updates.remindLater")}
                </button>
                {skipped ? (
                  <button type="button" className="ghost" onClick={onUnskipVersion}>
                    {t("updates.skippedVersion", { version: latestVersion })}
                  </button>
                ) : (
                  <button
                    type="button"
                    className="ghost"
                    onClick={() => {
                      onSkipVersion(latestVersion);
                      onClose();
                    }}
                  >
                    {t("updates.skipVersion", { version: latestVersion })}
                  </button>
                )}
              </div>
            </div>
          )}

          {activeInfo && (
            <div className="update-notes-section">
              <div className="update-meta-row">
                <strong>{t("updates.releaseNotes", { version: latestVersion })}</strong>
                <button
                  type="button"
                  className="ghost"
                  onClick={() => onOpenExternalUrl(activeInfo.releaseUrl)}
                >
                  GitHub ↗
                </button>
              </div>
              <pre className="update-notes">
                {activeInfo.notes?.trim() ? activeInfo.notes : t("updates.noReleaseNotes")}
              </pre>
            </div>
          )}

          {assets.length > 0 && (
            <div className="update-assets-section">
              <button
                type="button"
                className="ghost update-assets-toggle"
                onClick={() => setShowAllAssets((prev) => !prev)}
              >
                {showAllAssets ? "▾" : "▸"} {t("updates.allAssets")} ({assets.length})
              </button>
              {showAllAssets && (
                <div className="update-assets-list">
                  {assets.map((asset) => (
                    <div className="update-asset-row" key={asset.name}>
                      <div className="update-asset-info">
                        <span className="badge">{asset.platform}</span>
                        <span className="mono update-asset-name" title={asset.name}>
                          {asset.name}
                        </span>
                        {asset.size > 0 && <small>{formatAssetSize(asset.size)}</small>}
                      </div>
                      <div className="update-asset-btns">
                        <button
                          type="button"
                          disabled={isDownloadingUpdate}
                          onClick={() => onDownloadInstaller(asset.downloadUrl, asset.name)}
                        >
                          {t("updates.downloadAsset")}
                        </button>
                        <button
                          type="button"
                          className="ghost"
                          onClick={() => onCopyUrl(asset.downloadUrl)}
                        >
                          {t("updates.copyUrl")}
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          <div className="update-card update-settings-box">
            <strong>{t("updates.settingsHeading")}</strong>
            <label className="inline">
              <input
                type="checkbox"
                checked={settings.checkUpdatesOnStartup}
                onChange={(event) =>
                  onSettingsChange({
                    ...settings,
                    checkUpdatesOnStartup: event.target.checked,
                  })
                }
              />
              {t("updates.checkOnStartup")}
            </label>
            <label className="inline">
              <input
                type="checkbox"
                checked={settings.autoUpdateEnabled}
                onChange={(event) =>
                  onSettingsChange({
                    ...settings,
                    autoUpdateEnabled: event.target.checked,
                  })
                }
              />
              {t("updates.autoDownload")}
            </label>
            <div className="update-settings-grid">
              <label>
                {t("updates.checkInterval")}
                <select
                  disabled={!settings.checkUpdatesOnStartup}
                  value={String(settings.updateCheckIntervalHours)}
                  onChange={(event) =>
                    onSettingsChange({
                      ...settings,
                      updateCheckIntervalHours: Number(event.target.value),
                    })
                  }
                >
                  <option value="0">{t("updates.intervalStartup")}</option>
                  <option value="1">{t("updates.interval1h")}</option>
                  <option value="6">{t("updates.interval6h")}</option>
                  <option value="12">{t("updates.interval12h")}</option>
                  <option value="24">{t("updates.interval24h")}</option>
                </select>
              </label>
              <label>
                {t("updates.behavior")}
                <select
                  value={settings.updateAvailableBehavior}
                  onChange={(event) =>
                    onSettingsChange({
                      ...settings,
                      updateAvailableBehavior: event.target.value as UpdateAvailableBehavior,
                    })
                  }
                >
                  <option value="banner">{t("updates.behaviorBanner")}</option>
                  <option value="modal">{t("updates.behaviorModal")}</option>
                  <option value="badge-only">{t("updates.behaviorBadge")}</option>
                  <option value="auto-install">{t("updates.behaviorAuto")}</option>
                </select>
              </label>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}
