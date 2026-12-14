// SPDX-License-Identifier: AGPL-3.0-or-later
import type { AccessPolicy, MemberAccess, MediaKind } from "../../api/family";

export type GroupState = "all" | "some" | "none";

/** What one member's rules say about each of `ids`: the item's own exception, else the kind's default. */
export function groupState(access: MemberAccess, kind: MediaKind, ids: string[]): GroupState {
  const policy = (access.policies.find((p) => p.media_kind === kind)?.policy ?? "allow_all") as AccessPolicy;
  const exceptions = new Map(access.grants.filter((g) => g.media_kind === kind).map((g) => [g.item_id, g.effect]));
  let allowed = 0;
  for (const id of ids) {
    const effect = exceptions.get(id) ?? (policy === "allow_all" ? "allow" : "deny");
    if (effect === "allow") allowed++;
  }
  if (allowed === ids.length) return "all";
  return allowed === 0 ? "none" : "some";
}

/**
 * The full allow/deny lists to send once `ids` are all allowed or all denied for this member.
 * Only exceptions to the member's default are stored: writing the default itself would freeze
 * today's policy into every item, so a later change of the default would silently do nothing.
 */
export function withGroup(
  access: MemberAccess,
  kind: MediaKind,
  ids: string[],
  allow: boolean,
): { allow: string[]; deny: string[] } {
  const policy = access.policies.find((p) => p.media_kind === kind)?.policy ?? "allow_all";
  const effects = new Map(access.grants.filter((g) => g.media_kind === kind).map((g) => [g.item_id, g.effect]));
  const defaultAllows = policy === "allow_all";
  for (const id of ids) {
    if (allow === defaultAllows) effects.delete(id);
    else effects.set(id, allow ? "allow" : "deny");
  }
  const out = { allow: [] as string[], deny: [] as string[] };
  for (const [id, effect] of effects) (effect === "allow" ? out.allow : out.deny).push(id);
  return out;
}
