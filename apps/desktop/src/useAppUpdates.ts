import { useCallback, useEffect, useRef, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { TranslationKey, TranslationParams } from "./i18n";
import {
  DEFAULT_UPDATE_SETTINGS,
  type AppUpdateDownloadResult,
  type AppUpdateInfo,
  type AppUpdateProgressEvent,
  type UpdateSettings,
} from "./types";
import {
  findExpectedSha256ForUrl,
  isVersionSkipped,
  normalizeVersionString,
  resolvePrimaryAutoUpdateUrl,
  shouldTriggerPeriodicUpdateCheck,
} from "./UpdateModal";

const UPDATE_SETTINGS_KEY = "speedreplace.updateSettings.v1";
const UPDATE_CACHE_KEY = "speedreplace.updateCache.v1";

interface PersistedUpdateCache {
  updateInfo?: AppUpdateInfo | null;
  downloadedUpdate?: AppUpdateDownloadResult | null;
  downloadedVersion?: string | null;
  applyOnQuitPath?: string | null;
}

function loadUpdateSettings(): UpdateSettings {
  try {
    const raw = JSON.parse(localStorage.getItem(UPDATE_SETTINGS_KEY) ?? "null");
    if (!raw || typeof raw !== "object") return DEFAULT_UPDATE_SETTINGS;
    return {
      checkUpdatesOnStartup:
        typeof raw.checkUpdatesOnStartup === "boolean"
          ? raw.checkUpdatesOnStartup
          : DEFAULT_UPDATE_SETTINGS.checkUpdatesOnStartup,
      autoUpdateEnabled: Boolean(raw.autoUpdateEnabled),
      updateCheckIntervalHours:
        typeof raw.updateCheckIntervalHours === "number" && Number.isFinite(raw.updateCheckIntervalHours)
          ? raw.updateCheckIntervalHours
          : DEFAULT_UPDATE_SETTINGS.updateCheckIntervalHours,
      updateAvailableBehavior:
        raw.updateAvailableBehavior === "modal" ||
        raw.updateAvailableBehavior === "badge-only" ||
        raw.updateAvailableBehavior === "auto-install"
          ? raw.updateAvailableBehavior
          : "banner",
      skippedUpdateVersion:
        typeof raw.skippedUpdateVersion === "string" ? raw.skippedUpdateVersion : "",
    };
  } catch {
    return DEFAULT_UPDATE_SETTINGS;
  }
}

function loadUpdateCache(): PersistedUpdateCache {
  try {
    const raw = JSON.parse(localStorage.getItem(UPDATE_CACHE_KEY) ?? "null");
    return raw && typeof raw === "object" ? (raw as PersistedUpdateCache) : {};
  } catch {
    return {};
  }
}

export function useAppUpdates(options: {
  t: (key: TranslationKey, params?: TranslationParams) => string;
  onNotice: (text: string) => void;
  onError: (text: string) => void;
}) {
  const { t, onNotice, onError } = options;
  const initialCacheRef = useRef<PersistedUpdateCache | null>(null);
  if (initialCacheRef.current === null) {
    initialCacheRef.current = loadUpdateCache();
  }

  const [updateSettings, setUpdateSettings] = useState<UpdateSettings>(loadUpdateSettings);
  const [showUpdateModal, setShowUpdateModal] = useState(false);
  const [updateInfo, setUpdateInfo] = useState<AppUpdateInfo | null>(
    () => initialCacheRef.current?.updateInfo ?? null,
  );
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [updateBannerDismissed, setUpdateBannerDismissed] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<AppUpdateProgressEvent | null>(null);
  const [downloadedUpdate, setDownloadedUpdate] = useState<AppUpdateDownloadResult | null>(
    () => initialCacheRef.current?.downloadedUpdate ?? null,
  );
  const [downloadedVersion, setDownloadedVersion] = useState<string | null>(
    () => initialCacheRef.current?.downloadedVersion ?? null,
  );
  const [applyOnQuitPath, setApplyOnQuitPath] = useState<string | null>(
    () => initialCacheRef.current?.applyOnQuitPath ?? null,
  );
  const [isDownloadingUpdate, setIsDownloadingUpdate] = useState(false);
  const [isApplyingUpdate, setIsApplyingUpdate] = useState(false);

  const autoDownloadedVersionRef = useRef<string | null>(null);
  const updateInfoRef = useRef<AppUpdateInfo | null>(updateInfo);
  updateInfoRef.current = updateInfo;

  useEffect(() => {
    try {
      localStorage.setItem(UPDATE_SETTINGS_KEY, JSON.stringify(updateSettings));
    } catch {
      // ignore storage quota errors
    }
  }, [updateSettings]);

  useEffect(() => {
    try {
      localStorage.setItem(
        UPDATE_CACHE_KEY,
        JSON.stringify({
          updateInfo,
          downloadedUpdate,
          downloadedVersion,
          applyOnQuitPath,
        }),
      );
    } catch {
      // ignore storage quota errors
    }
  }, [updateInfo, downloadedUpdate, downloadedVersion, applyOnQuitPath]);

  useEffect(() => {
    if (!isTauri()) return;
    const cachedPath = initialCacheRef.current?.downloadedUpdate?.filePath;
    const cachedQuit = initialCacheRef.current?.applyOnQuitPath;
    if (!cachedPath) return;
    void invoke<boolean>("check_file_exists_local", { path: cachedPath }).then((exists) => {
      if (!exists) {
        setDownloadedUpdate(null);
        setDownloadedVersion(null);
        setApplyOnQuitPath(null);
      } else if (cachedQuit && cachedQuit === cachedPath) {
        void invoke("schedule_app_update_on_exit", { filePath: cachedQuit }).catch(() => {
          setApplyOnQuitPath(null);
        });
      }
    });
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    const unlisten = listen<AppUpdateProgressEvent>("app-update-progress", ({ payload }) => {
      setUpdateProgress(payload);
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, []);

  const openExternalUrl = useCallback(
    async (url: string) => {
      if (!url) return;
      if (!isTauri()) {
        window.open(url, "_blank", "noopener,noreferrer");
        return;
      }
      try {
        await invoke("open_external_url", { url });
      } catch (reason) {
        onError(String(reason));
      }
    },
    [onError],
  );

  const downloadInstaller = useCallback(
    async (
      targetUrl?: string,
      fileName?: string,
      silent = false,
    ): Promise<AppUpdateDownloadResult | null> => {
      if (!isTauri()) return null;
      const current = updateInfoRef.current;
      const url =
        targetUrl ||
        current?.downloadUrl ||
        current?.autoUpdateUrl ||
        resolvePrimaryAutoUpdateUrl(current);
      if (!url) {
        if (current?.releaseUrl) {
          await openExternalUrl(current.releaseUrl);
        }
        return null;
      }
      const expectedSha256 = findExpectedSha256ForUrl(current, url);
      const matchedTrack = current?.tracks?.find(
        (track) =>
          track.downloadUrl === url ||
          track.autoUpdateUrl === url ||
          track.assets?.some((asset) => asset.downloadUrl === url),
      );
      setIsDownloadingUpdate(true);
      try {
        const result = await invoke<AppUpdateDownloadResult>("download_app_update", {
          url,
          fileName: fileName ?? null,
          expectedSha256,
        });
        setDownloadedUpdate(result);
        setDownloadedVersion(matchedTrack?.latestVersion ?? current?.latestVersion ?? null);
        if (!silent) {
          onNotice(t("updates.noticeDownloaded", { name: result.fileName }));
        }
        return result;
      } catch (reason) {
        const text = String(reason);
        if (/cancel/i.test(text)) {
          if (!silent) onNotice(t("updates.noticeCancelled"));
        } else if (!silent) {
          onError(text);
        }
        return null;
      } finally {
        setIsDownloadingUpdate(false);
      }
    },
    [onError, onNotice, openExternalUrl, t],
  );

  const cancelDownload = useCallback(async () => {
    if (!isTauri()) return;
    await invoke("cancel_app_update_download");
  }, []);

  const applyDownloadedUpdate = useCallback(
    async (filePath: string, restartApp = true) => {
      if (!isTauri() || !filePath) return;
      setIsApplyingUpdate(true);
      try {
        await invoke("apply_downloaded_app_update", { filePath, restartApp });
      } catch (reason) {
        onError(String(reason));
      } finally {
        setIsApplyingUpdate(false);
      }
    },
    [onError],
  );

  const toggleApplyOnQuit = useCallback(
    async (filePath?: string | null) => {
      if (!isTauri()) return;
      const target = filePath ?? downloadedUpdate?.filePath ?? null;
      try {
        if (applyOnQuitPath && (!target || applyOnQuitPath === target)) {
          await invoke("schedule_app_update_on_exit", { filePath: null });
          setApplyOnQuitPath(null);
          onNotice(t("updates.noticeCancelledQuit"));
        } else if (target) {
          await invoke("schedule_app_update_on_exit", { filePath: target });
          setApplyOnQuitPath(target);
          onNotice(t("updates.noticeScheduledQuit"));
        }
      } catch (reason) {
        onError(String(reason));
      }
    },
    [applyOnQuitPath, downloadedUpdate?.filePath, onError, onNotice, t],
  );

  const autoUpdateNow = useCallback(
    async (overrideInfo?: AppUpdateInfo) => {
      const target = overrideInfo ?? updateInfoRef.current;
      if (!isTauri() || !target) return;
      if (
        downloadedUpdate?.filePath &&
        downloadedVersion &&
        normalizeVersionString(downloadedVersion) === normalizeVersionString(target.latestVersion)
      ) {
        await applyDownloadedUpdate(downloadedUpdate.filePath, true);
        return;
      }
      const autoUrl = resolvePrimaryAutoUpdateUrl(target);
      if (!autoUrl) {
        await openExternalUrl(target.releaseUrl);
        return;
      }
      const downloaded = await downloadInstaller(autoUrl, undefined, false);
      if (downloaded?.filePath && downloaded.canAutoApply) {
        await applyDownloadedUpdate(downloaded.filePath, true);
      }
    },
    [applyDownloadedUpdate, downloadInstaller, downloadedUpdate, downloadedVersion, openExternalUrl],
  );

  const revealDownloadedUpdate = useCallback(
    async (filePath: string) => {
      if (!isTauri() || !filePath) return;
      try {
        await invoke("reveal_downloaded_update", { filePath });
      } catch (reason) {
        onError(String(reason));
      }
    },
    [onError],
  );

  const copyUrl = useCallback(
    async (url: string) => {
      try {
        await navigator.clipboard.writeText(url);
        onNotice(t("updates.copiedUrl"));
      } catch {
        // ignore clipboard denial
      }
    },
    [onNotice, t],
  );

  const skipVersion = useCallback((version: string) => {
    const normalized = normalizeVersionString(version);
    if (!normalized) return;
    setUpdateSettings((prev) => ({ ...prev, skippedUpdateVersion: normalized }));
    setUpdateBannerDismissed(true);
  }, []);

  const unskipVersion = useCallback(() => {
    setUpdateSettings((prev) => ({ ...prev, skippedUpdateVersion: "" }));
    setUpdateBannerDismissed(false);
  }, []);

  const checkUpdates = useCallback(
    async (silent = false) => {
      if (!isTauri()) return;
      setCheckingUpdates(true);
      try {
        const info = await invoke<AppUpdateInfo>("check_app_updates", {
          ifNoneMatch: updateInfoRef.current?.etag ?? null,
        });
        setUpdateInfo(info);

        if (
          !info.hasUpdate ||
          (downloadedVersion &&
            normalizeVersionString(downloadedVersion) !== normalizeVersionString(info.latestVersion))
        ) {
          setDownloadedUpdate(null);
          setDownloadedVersion(null);
          if (applyOnQuitPath) {
            void invoke("schedule_app_update_on_exit", { filePath: null }).catch(() => {});
            setApplyOnQuitPath(null);
          }
        }

        if (info.hasUpdate) {
          const skipped = isVersionSkipped(info.latestVersion, updateSettings.skippedUpdateVersion);
          const behavior = updateSettings.updateAvailableBehavior;
          if (!silent) {
            setUpdateBannerDismissed(false);
            onNotice(t("updates.noticeAvailable", { version: info.latestVersion }));
            setShowUpdateModal(true);
          } else if (!skipped) {
            setUpdateBannerDismissed(behavior === "badge-only");
            if (behavior === "modal") {
              setShowUpdateModal(true);
            }
            if (
              (updateSettings.autoUpdateEnabled || behavior === "auto-install") &&
              autoDownloadedVersionRef.current !== info.latestVersion &&
              !(
                downloadedUpdate?.filePath &&
                downloadedVersion &&
                normalizeVersionString(downloadedVersion) ===
                  normalizeVersionString(info.latestVersion)
              )
            ) {
              const autoUrl = resolvePrimaryAutoUpdateUrl(info);
              if (autoUrl) {
                autoDownloadedVersionRef.current = info.latestVersion;
                void downloadInstaller(autoUrl, undefined, true);
              }
            }
          }
        } else if (!silent) {
          onNotice(t("updates.noticeUpToDate", { version: info.currentVersion }));
        }
      } catch (reason) {
        if (!silent) {
          onError(String(reason));
        }
      } finally {
        setCheckingUpdates(false);
      }
    },
    [
      applyOnQuitPath,
      downloadInstaller,
      downloadedUpdate?.filePath,
      downloadedVersion,
      onError,
      onNotice,
      t,
      updateSettings.autoUpdateEnabled,
      updateSettings.skippedUpdateVersion,
      updateSettings.updateAvailableBehavior,
    ],
  );

  const startupCheckedRef = useRef(false);
  useEffect(() => {
    if (!isTauri() || startupCheckedRef.current) return;
    if (!updateSettings.checkUpdatesOnStartup) return;
    startupCheckedRef.current = true;
    const timer = window.setTimeout(() => {
      void checkUpdates(true);
    }, 2500);
    return () => window.clearTimeout(timer);
  }, [checkUpdates, updateSettings.checkUpdatesOnStartup]);

  useEffect(() => {
    if (!isTauri() || !updateSettings.checkUpdatesOnStartup) return;
    if (updateSettings.updateCheckIntervalHours <= 0) return;

    const maybeCheck = () => {
      if (
        shouldTriggerPeriodicUpdateCheck({
          autoCheckEnabled: updateSettings.checkUpdatesOnStartup,
          intervalHours: updateSettings.updateCheckIntervalHours,
          lastCheckedAtMs: updateInfo?.checkedAtMs ?? null,
          nowMs: Date.now(),
          isChecking: checkingUpdates,
        })
      ) {
        void checkUpdates(true);
      }
    };

    const timer = window.setInterval(maybeCheck, 60 * 1000);
    window.addEventListener("focus", maybeCheck);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", maybeCheck);
    };
  }, [
    checkUpdates,
    checkingUpdates,
    updateInfo?.checkedAtMs,
    updateSettings.checkUpdatesOnStartup,
    updateSettings.updateCheckIntervalHours,
  ]);

  const showBanner = Boolean(
    updateInfo?.hasUpdate &&
      !updateBannerDismissed &&
      !isVersionSkipped(updateInfo.latestVersion, updateSettings.skippedUpdateVersion),
  );

  return {
    updateSettings,
    setUpdateSettings,
    showUpdateModal,
    setShowUpdateModal,
    updateInfo,
    checkingUpdates,
    showBanner,
    dismissBanner: () => setUpdateBannerDismissed(true),
    updateProgress,
    downloadedUpdate,
    applyOnQuitPath,
    isDownloadingUpdate,
    isApplyingUpdate,
    checkUpdates: () => void checkUpdates(false),
    downloadInstaller: (url?: string, fileName?: string) => void downloadInstaller(url, fileName, false),
    cancelDownload: () => void cancelDownload(),
    applyDownloadedUpdate: (filePath: string, restartApp: boolean) =>
      void applyDownloadedUpdate(filePath, restartApp),
    revealDownloadedUpdate: (filePath: string) => void revealDownloadedUpdate(filePath),
    toggleApplyOnQuit: (filePath?: string | null) => void toggleApplyOnQuit(filePath),
    autoUpdateNow: (targetInfo?: AppUpdateInfo) => void autoUpdateNow(targetInfo),
    openExternalUrl: (url: string) => void openExternalUrl(url),
    copyUrl: (url: string) => void copyUrl(url),
    skipVersion,
    unskipVersion,
  };
}
