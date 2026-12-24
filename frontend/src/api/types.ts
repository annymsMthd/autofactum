export type StatusSettings = {
  status: string;
  app_slug?: string | null;
  installation_id?: number | null;
  provider_subject?: string | null;
  repositories?: string[];
  available_repositories?: string[];
  [key: string]: unknown;
};

export type RunSummary = {id: string; status: string; created_at?: string; [key: string]: unknown};
export type RunDetails = {
  id?: string;
  status?: string;
  events?: unknown[];
  nodes?: unknown[];
  [key: string]: unknown;
};
export type Approval = {run_id: string; node_id: string; policy: string; action_sha256: string};
export type ApprovalData = {
  approvals: Approval[];
  discord_human_gates: Array<Record<string, unknown>>;
  github_merges: Array<Record<string, unknown>>;
  pull_request_gates: Array<Record<string, unknown>>;
};
export type Destination = {guildId: string; channelId: string; threadId?: string};
export type DiscordSettings = {
  id?: string;
  status: string;
  application_id?: string;
  destinations: Destination[];
};
export type Human = {id: string; display_name: string};
export type IdentityLink = Record<string, unknown> & {
  human_identity_id: string;
  user_id: string;
  guild_id?: string;
  lifecycle_state: string;
};
export type ReactionWatch = Record<string, unknown> & {
  id?: string;
  provider_message_id: string;
  status: string;
  connection_id: string;
  destination: Destination;
};
export type Interaction = Record<string, unknown> & {
  emoji: string;
  provider_subject: string;
  trusted: boolean;
  provider_message_id: string;
  outcome: string;
  human_identity_id?: string;
};
