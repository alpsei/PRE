// Choices that outlive a single step. Steps read them when they build a request and call
// `notify()` after changing them, so the rail and the bundle gauge stay current.
import type { BackupPlan, DriveInfo, LaunchInfo, TargetKind, UnattendRequest } from "./types";

export const GIB = 1024 ** 3;
/** Blobs on FAT-family drives are cut into parts of this size (compressor::PART_SIZE). */
export const PART_SIZE = 2 * GIB;

export interface WizardState {
  /** The system the backup will be restored onto (a preview; the backup itself is source-OS data). */
  target: TargetKind;
  /** Back up the Linux boot files found on the EFI partition. */
  bootGuard: boolean;
  unattend: {
    windows: boolean;
    ubuntu: boolean;
    fedora: boolean;
    dry_run: boolean;
    language: string;
    windows_time_zone: string;
    locale: string;
    keyboard: string;
    linux_time_zone: string;
  };
  drive: DriveInfo | null;
  plan: BackupPlan | null;
  launch: LaunchInfo;
}

export const state: WizardState = {
  target: "windows",
  bootGuard: false,
  unattend: {
    windows: false,
    ubuntu: false,
    fedora: false,
    dry_run: false,
    language: "en-US",
    windows_time_zone: "UTC",
    locale: "en_US.UTF-8",
    keyboard: "us",
    linux_time_zone: "UTC",
  },
  drive: null,
  plan: null,
  launch: { auto_restore: false, dry_run: false, bundle: null, target_user: null, os: "windows" },
};

/** The answer-file choices as a request, or null when no file is ticked. */
export function unattendRequest(): UnattendRequest | null {
  const u = state.unattend;
  return u.windows || u.ubuntu || u.fedora ? { ...u } : null;
}

const listeners = new Set<() => void>();
export const subscribe = (fn: () => void) => void listeners.add(fn);
export const notify = () => listeners.forEach((fn) => fn());

/** Zero-based step indexes for `Ctx.go` and `Ctx.markDone`. */
export const STEP = { scan: 0, safety: 1, build: 2, restore: 3 } as const;
