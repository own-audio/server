// SPDX-License-Identifier: AGPL-3.0-or-later
import { useEffect, useRef, useState } from "react";
import { useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { getFamily, getMemberAccess, replaceMemberGrants, type MediaKind } from "../../api/family";
import { Button, Dialog, DialogContent, Skeleton, toast } from "../ui";
import { useT } from "../../i18n";
import { groupState, withGroup } from "./groupAccess";

/**
 * Who may hear a whole group of items — an album, an artist, a series — chosen from the group
 * rather than item by item. The server only knows items, so Save writes each changed member's
 * exceptions for every item in the group through the same grants the member's own settings
 * use; the two screens cannot disagree. Items added to the group later start from the
 * member's default again.
 *
 * `privateIds` are the owner's items not shared yet. Saving shares them first and then writes
 * the grants in the same step, so "only for Jana" never has to pass through "everyone".
 *
 * Family admins only; owners and admins are not listed as controls because the server grants
 * them access unconditionally.
 */
export default function GroupAccessDialog({
  kind,
  sharedIds,
  privateIds,
  share,
  title,
  onClose,
  onSaved,
}: {
  kind: MediaKind;
  sharedIds: string[];
  privateIds: string[];
  share: (ids: string[]) => Promise<void>;
  title: string;
  onClose: () => void;
  onSaved: () => void;
}) {
  const { t } = useT();
  const qc = useQueryClient();
  const { data: family } = useQuery({ queryKey: ["family"], queryFn: getFamily, retry: false });
  const members = (family?.members ?? []).filter((m) => m.role !== "family_admin" && m.is_active && !m.pending);
  const allIds = [...sharedIds, ...privateIds];

  const accesses = useQueries({
    queries: members.map((m) => ({
      queryKey: ["member-access", m.user_id],
      queryFn: () => getMemberAccess(m.user_id),
      retry: false,
    })),
  });

  // A member is "all" only when the items already shared are open to them and nothing is still private.
  const initial = (i: number): "all" | "some" | "none" | undefined => {
    const access = accesses[i]?.data;
    if (!access) return undefined;
    const s = sharedIds.length === 0 ? "none" : groupState(access, kind, sharedIds);
    if (s === "all" && privateIds.length > 0) return "some";
    return s;
  };

  const [picked, setPicked] = useState<Record<string, boolean>>({});
  // An empty member list is loaded too: an admin alone in the family can still share.
  const loaded = !!family && accesses.every((a) => a.data);
  const seeded = useRef(false);
  useEffect(() => {
    if (!loaded || seeded.current) return;
    seeded.current = true;
    setPicked(Object.fromEntries(members.map((m, i) => [m.user_id, initial(i) === "all"])));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loaded]);

  const save = useMutation({
    mutationFn: async () => {
      if (privateIds.length > 0) await share(privateIds);
      for (const [i, m] of members.entries()) {
        const want = picked[m.user_id] ?? false;
        // Skip anyone whose answer is unchanged and who has nothing newly shared to be told about.
        if (privateIds.length === 0 && initial(i) === (want ? "all" : "none")) continue;
        // Read just before writing: the endpoint replaces the whole list, so a stale copy would
        // undo an exception somebody added a moment ago.
        const fresh = await getMemberAccess(m.user_id);
        const next = withGroup(fresh, kind, allIds, want);
        await replaceMemberGrants(m.user_id, kind, next.allow, next.deny);
      }
    },
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["member-access"] });
      void qc.invalidateQueries({ queryKey: ["audience"] });
      onSaved();
      onClose();
      toast.success(t("library.group.saved"));
    },
    onError: () => {
      onSaved();
      toast.error(t("library.group.failed"));
    },
  });

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent
        title={t("library.group.title", { name: title })}
        description={t("library.group.description", { count: allIds.length })}
        footer={
          <>
            <Button variant="ghost" onClick={onClose}>{t("common.action.cancel")}</Button>
            <Button disabled={!loaded} loading={save.isPending} onClick={() => save.mutate()}>{t("common.action.save")}</Button>
          </>
        }
      >
        {members.length === 0 ? (
          <p className="text-sm text-muted">{t("library.group.nobody")}</p>
        ) : (
          <>
          <div className="mb-2 inline-flex rounded-pill bg-bg-alt p-0.5">
            {([["everyone", true], ["none", false]] as const).map(([key, on]) => (
              <button
                key={key}
                type="button"
                disabled={!loaded || save.isPending}
                onClick={() => setPicked(Object.fromEntries(members.map((m) => [m.user_id, on])))}
                className="rounded-pill px-2.5 py-1 text-xs font-medium text-muted transition-colors hover:text-fg"
              >
                {t(key === "everyone" ? "library.audience.everyone" : "library.group.none")}
              </button>
            ))}
          </div>
          <ul className="divide-y divide-border rounded-card border border-border">
            {members.map((m, i) => {
              const name = m.display_label ?? m.display_name;
              if (!loaded) return <li key={m.user_id} className="px-3 py-2"><Skeleton className="h-5" /></li>;
              const was = initial(i);
              return (
                <li key={m.user_id} className="flex items-center gap-2.5 px-3 py-2">
                  <input
                    type="checkbox"
                    checked={picked[m.user_id] ?? false}
                    disabled={save.isPending}
                    onChange={(e) => setPicked((p) => ({ ...p, [m.user_id]: e.target.checked }))}
                    aria-label={t("library.audience.let", { name })}
                    className="h-4 w-4 accent-[var(--accent)]"
                  />
                  <span className="min-w-0 flex-1 truncate text-sm">{name}</span>
                  {was === "some" && <span className="text-xs text-muted">{t("library.group.some")}</span>}
                </li>
              );
            })}
          </ul>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
