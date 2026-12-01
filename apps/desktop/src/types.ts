export const APP_VERSION = "1.2.0";

export type RuleMode = "literal" | "regex";

export interface ReplacementRule {
  id: string;
  enabled: boolean;
  search: string;
  replacement: string;
  mode: RuleMode;
  caseSensitive: boolean;
  wholeWord: boolean;
  multiline: boolean;
  dotMatchesNewLine: boolean;
  description: string;
}

export interface RuleValidation {
  ruleId: string;
  level: "error" | "warning";
  message: string;
}

export interface ScanRequest {
  targets: string[];
  filters: {
    includes: string[];
    excludes: string[];
    maxFileSize: number;
    recursive: boolean;
  };
  rules: ReplacementRule[];
  encodingOverrides: Record<string, string>;
  defaultEncodingOverride: string | null;
}

export interface DiffHunk {
  id: string;
  oldStart: number;
  oldLen: number;
  replacement: string;
  diff: string;
}

export interface FilePreview {
  path: string;
  sourceHash: string;
  resultHash: string;
  encoding: { name: string; hasBom: boolean; confidence: string } | null;
  lineEndings: string;
  matchCount: number;
  diff: string;
  hunks: DiffHunk[];
  changed: boolean;
  selected: boolean;
  warnings: string[];
  error: string | null;
  canonicalParent?: string;
}

export interface RulePreset {
  id: string;
  name: string;
  rules: ReplacementRule[];
}

export interface ScanResult {
  id: string;
  request: ScanRequest;
  files: FilePreview[];
  summary: { discovered: number; scanned: number; changed: number; matches: number; skipped: number; failed: number };
  createdAt: string;
}

export interface OperationManifest {
  schemaVersion: number;
  id: string;
  scanId: string;
  createdAt: string;
  status: "running" | "completed" | "cancelled" | "interrupted";
  finishedAt: string | null;
  totalFiles: number;
  processedFiles: number;
  files: Array<{
    path: string;
    sourceHash: string;
    resultHash: string;
    backupFile: string;
    status: "pending" | "changed" | "restored" | "skipped" | "conflict" | "failed";
    message: string | null;
    canonicalParent?: string;
  }>;
}

export interface AppUpdateAsset {
  name: string;
  downloadUrl: string;
  size: number;
  platform: string;
  kind: string;
  digest: string | null;
}

export interface AppUpdateTrack {
  major: number;
  channelLabel: string;
  latestVersion: string;
  hasUpdate: boolean;
  isCurrentMajor: boolean;
  isMajorUpgrade: boolean;
  releaseUrl: string;
  releaseName: string;
  publishedAt: string | null;
  notes: string;
  downloadUrl: string | null;
  autoUpdateUrl: string | null;
  canInPlaceUpdate: boolean;
  assets: AppUpdateAsset[];
}

export interface AppUpdateInfo {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseUrl: string;
  releaseName: string;
  publishedAt: string | null;
  notes: string;
  downloadUrl: string | null;
  autoUpdateUrl: string | null;
  canInPlaceUpdate: boolean;
  assets: AppUpdateAsset[];
  tracks: AppUpdateTrack[];
  checkedAtMs: number;
  etag: string | null;
  notModified: boolean;
}

export interface AppUpdateProgressEvent {
  phase: string;
  downloadedBytes: number;
  totalBytes: number | null;
  percent: number | null;
  filePath: string | null;
  message: string;
}

export interface AppUpdateDownloadResult {
  filePath: string;
  fileName: string;
  bytes: number;
  canAutoApply: boolean;
  sha256: string;
  verified: boolean;
}

export type UpdateAvailableBehavior = "banner" | "modal" | "badge-only" | "auto-install";

export interface UpdateSettings {
  checkUpdatesOnStartup: boolean;
  autoUpdateEnabled: boolean;
  updateCheckIntervalHours: number;
  updateAvailableBehavior: UpdateAvailableBehavior;
  skippedUpdateVersion: string;
}

export const DEFAULT_UPDATE_SETTINGS: UpdateSettings = {
  checkUpdatesOnStartup: true,
  autoUpdateEnabled: false,
  updateCheckIntervalHours: 6,
  updateAvailableBehavior: "banner",
  skippedUpdateVersion: "",
};

export const DEFAULT_EXCLUDES = [
  "**/.git/**", "**/.svn/**", "**/.hg/**", "**/node_modules/**",
  "**/target/**", "**/dist/**", "**/build/**", "**/.speedreplace/**",
];

export function newRule(): ReplacementRule {
  return {
    id: crypto.randomUUID(),
    enabled: true,
    search: "",
    replacement: "",
    mode: "literal",
    caseSensitive: true,
    wholeWord: false,
    multiline: true,
    dotMatchesNewLine: false,
    description: "",
  };
}
