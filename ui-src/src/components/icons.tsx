// One icon per recurring concept, shared by every workspace (Spec 42, ADR-0043).
// Brands live in BrandMark.tsx; health lives in StatusIcon.
import {
  Activity,
  AlarmClock,
  Archive,
  ArrowLeftRight,
  Bot,
  Check,
  ClipboardCheck,
  Columns2,
  Cpu,
  Diff,
  Eye,
  FlaskConical,
  FolderGit2,
  FolderTree,
  GitBranch,
  Hand,
  HardDrive,
  Library,
  Lock,
  MemoryStick,
  Network,
  Pin,
  Play,
  Plus,
  Puzzle,
  Radar,
  RefreshCw,
  Repeat,
  Ruler,
  ScanSearch,
  ScrollText,
  Server,
  Shield,
  Square,
  Tag,
  Terminal,
  Trash2,
  TrendingDown,
  TrendingUp,
  TriangleAlert,
  Undo2,
  Webhook,
  type LucideIcon,
} from "lucide-react";

const ICONS = {
  // Resources and hardware
  cpu: Cpu,
  ram: MemoryStick,
  swap: ArrowLeftRight,
  disk: HardDrive,
  network: Network,
  host: Server,
  // Work and code
  repo: FolderGit2,
  branch: GitBranch,
  worktree: FolderTree,
  catalog: Tag,
  hub: Library,
  eval: ClipboardCheck,
  // Agents and execution
  worker: Bot,
  watch: Eye,
  start: Play,
  stop: Square,
  takeover: Hand,
  handback: Undo2,
  terminal: Terminal,
  split: Columns2,
  diff: Diff,
  // Tracing and Method
  trace: Activity,
  loop: Repeat,
  pin: Pin,
  l0: ScrollText,
  l1: Puzzle,
  l2: Archive,
  experiment: FlaskConical,
  up: TrendingUp,
  down: TrendingDown,
  rule: Ruler,
  hook: Webhook,
  // Security, governance and human actions
  shield: Shield,
  watchdog: AlarmClock,
  sensor: Radar,
  lock: Lock,
  check: Check,
  preview: ScanSearch,
  cleanup: Trash2,
  sync: RefreshCw,
  create: Plus,
  alert: TriangleAlert,
} satisfies Record<string, LucideIcon>;

export type DomainIconName = keyof typeof ICONS;

/** A decorative concept icon. The visible label beside it carries the meaning. */
export function DomainIcon({
  name,
  size = 14,
  className,
}: {
  name: DomainIconName;
  size?: 14 | 16;
  className?: string;
}) {
  const Icon = ICONS[name];
  return (
    <Icon
      size={size}
      strokeWidth={1.6}
      aria-hidden="true"
      focusable="false"
      data-icon={name}
      className={className ? `domain-icon ${className}` : "domain-icon"}
    />
  );
}

/** The verb icon for a guarded action. An unknown action keeps a plain button. */
const ACTION_ICONS: Record<string, DomainIconName> = {
  "account.guided_auth": "lock",
  "account.refresh_token": "sync",
  "backpass.run": "eval",
  "catalog.init": "catalog",
  "component.check_pins": "check",
  "experiment.propose": "preview",
  "experiment.run": "experiment",
  "fleet.init": "create",
  "fleet.sync": "sync",
  "fleet.sync_preview": "preview",
  "host.tune_resources": "cpu",
  "housekeep.safe_reclaim": "cleanup",
  "inspect.clean": "cleanup",
  "inspect.clean_preview": "preview",
  "job.dispatch": "start",
  "mcp.proposal_decide": "check",
  "project.evaluate": "eval",
  "retro.dataset": "eval",
  "retro.pin_trace": "pin",
  "retro.run": "eval",
  "security.bootstrap": "sensor",
  "security.scan": "shield",
  "security.watchdog": "watchdog",
  "tracing.auth_init": "lock",
  "tracing.canary": "trace",
};
export const actionIcon = (id: unknown): DomainIconName | undefined =>
  typeof id === "string" && Object.hasOwn(ACTION_ICONS, id)
    ? ACTION_ICONS[id]
    : undefined;
