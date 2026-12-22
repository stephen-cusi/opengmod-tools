import type { LaunchProfile } from "../types/models";

export function formatHex(value: number | string | null | undefined, pad = 0): string {
  if (value === null || value === undefined || value === "") return "--";
  if (typeof value === "string") {
    return value.startsWith("0x") || value.startsWith("0X") ? value : `0x${value}`;
  }
  const hex = Math.max(0, value).toString(16).toUpperCase();
  return `0x${pad > 0 ? hex.padStart(pad, "0") : hex}`;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const exponent = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / Math.pow(1024, exponent);
  return `${value >= 100 || exponent === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[exponent]}`;
}

export function formatDuration(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds));
  const h = Math.floor(safe / 3600);
  const m = Math.floor((safe % 3600) / 60);
  const s = safe % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  if (h > 0) return `${pad(h)}:${pad(m)}:${pad(s)}`;
  return `${pad(m)}:${pad(s)}`;
}

export function formatTimestamp(value: string | number | null | undefined): string {
  if (value === null || value === undefined || value === "") return "--";
  const date =
    typeof value === "number"
      ? new Date(value > 10_000_000_000 ? value : value * 1000)
      : new Date(value);
  if (Number.isNaN(date.getTime())) return String(value);
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  return `${y}-${m}-${d} ${hh}:${mm}`;
}

export function buildLaunchArgs(profile: LaunchProfile): string[] {
  const args: string[] = [];
  if (profile.branch.trim()) {
    args.push("-branch", profile.branch.trim());
  }
  if (profile.windowed) args.push("-windowed");
  if (profile.noborder) args.push("-noborder");
  if (profile.width !== null && profile.width > 0) args.push("-w", String(profile.width));
  if (profile.height !== null && profile.height > 0) args.push("-h", String(profile.height));
  if (profile.novid) args.push("-novid");
  if (profile.console) args.push("-console");
  if (profile.condebug) args.push("-condebug");
  if (profile.nocrashdialog) args.push("-nocrashdialog");
  if (profile.nosteam) args.push("-nosteam");
  if (profile.insecure) args.push("-insecure");
  if (profile.nomouse) args.push("-nomouse");
  if (profile.nojoy) args.push("-nojoy");
  if (profile.nosound) args.push("-nosound");
  if (profile.map.trim()) args.push("+map", profile.map.trim());
  if (profile.mat_picmip !== null && Number.isFinite(profile.mat_picmip)) {
    args.push("+mat_picmip", String(profile.mat_picmip));
  }
  if (profile.extra_args.trim()) {
    const tokens = profile.extra_args.trim().match(/(?:[^\s"]+|"[^"]*")+/g) ?? [];
    args.push(...tokens);
  }
  return args;
}

export function buildFullCommandLine(executable: string, profile: LaunchProfile): string {
  const exe = executable.trim() || "hl2_launcher.exe";
  const quotedExe = exe.includes(" ") ? `"${exe}"` : exe;
  const args = buildLaunchArgs(profile).map((arg) =>
    arg.includes(" ") && !arg.startsWith("\"") ? `"${arg}"` : arg
  );
  return [quotedExe, ...args].join(" ");
}
