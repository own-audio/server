// SPDX-License-Identifier: AGPL-3.0-or-later
// The metadata organizer (docs/metadata-organizer-plan.md, O2–O4): your songs
// as a table to filter and edit, MusicBrainz beside it to compare and apply,
// and the history of every save with Undo — in Picard's spirit, except that
// nothing is ever written to a file.
import { useMemo, useState, type ReactNode } from "react";
import { keepPreviousData, useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AudioLines, Check, History, ImageUp, ListFilter, Loader2, Pause, Pencil, Play, Search, Undo2, X } from "lucide-react";
import * as Popover from "@radix-ui/react-popover";
import {
  EDITABLE,
  applyRelease,
  findContributors,
  mergeContributor,
  updateContributor,
  getFacets,
  identifyTrack,
  listBatches,
  listEdits,
  listOrganize,
  saveTracks,
  searchRecordings,
  searchReleases,
  releaseTracks,
  undoBatch,
  uploadCover,
  type Contributor,
  type EditBatch,
  type Facets,
  type OrganizeFilter,
  type OrganizeTrack,
  type ReleaseTrack,
  type RecordingCandidate,
  type RecordingRelease,
  recordingReleases,
  soundRecordings,
  isGenericTitle,
  type ReleaseCandidate,
  type TrackFields,
} from "../../api/organize";
import { identifyError } from "../../api/identify";
import { CoverArchiveThumb } from "../../components/CoverArchiveThumb";
import { Button, Cover, Dialog, DialogContent, Input, Pill, SegmentedControl, Skeleton, toast } from "../../components/ui";
import { useServerFeatures } from "../../lib/features";
import { playOne } from "../../lib/play";
import { usePlayerStore } from "../../store/playerStore";
import { cn } from "../../lib/cn";
import { intlLocale, useT } from "../../i18n";

type View = "songs" | "history";
type Drafts = Record<string, TrackFields>;

const QUICK = ["unidentified", "no_cover", "no_year", "no_genre", "edited", "duplicates"] as const;

/** The table's columns: what each shows, and whether it can be edited in place. */
const COLUMNS: { key: keyof OrganizeTrack; sort?: string; editable?: boolean; numeric?: boolean; width: string }[] = [
  { key: "track_number", sort: "track", editable: true, numeric: true, width: "w-12" },
  { key: "title", sort: "title", editable: true, width: "min-w-[12rem]" },
  { key: "artist", sort: "artist", editable: true, width: "min-w-[9rem]" },
  { key: "album", sort: "album", editable: true, width: "min-w-[9rem]" },
  { key: "album_artist", sort: "album_artist", editable: true, width: "min-w-[8rem]" },
  { key: "genre", sort: "genre", editable: true, width: "min-w-[6rem]" },
  { key: "disc_number", sort: "disc", editable: true, numeric: true, width: "w-12" },
  { key: "year", sort: "year", width: "w-14" },
  { key: "path", sort: "path", width: "min-w-[12rem]" },
];

function clock(secs?: number | null): string {
  if (!secs && secs !== 0) return "";
  return `${Math.floor(secs / 60)}:${String(Math.floor(secs % 60)).padStart(2, "0")}`;
}

type Loose = (key: string, params?: Record<string, unknown>) => string;

/** For keys built at run time (a column's, a source's): every one exists in
 *  i18n/strings/music.json, which the type cannot see through a template. */
function loose(t: unknown): Loose {
  return t as Loose;
}

/** `no_cover` → `noCover`: the catalogue's keys from the API's names. */
function camel(name: string): string {
  return name.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());
}

function errorText(e: unknown, fallback: string): string {
  return identifyError(e, fallback);
}

export default function OrganizePage() {
  const { t } = useT();
  const qc = useQueryClient();
  const [view, setView] = useState<View>("songs");
  // Opens on the songs that need the most work.
  const [filter, setFilter] = useState<OrganizeFilter>({ unidentified: true });
  const [search, setSearch] = useState("");
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [drafts, setDrafts] = useState<Drafts>({});
  const [bulkOpen, setBulkOpen] = useState(false);
  const cover = useMutation({
    mutationFn: async (file: File) => {
      const batch = crypto.randomUUID();
      for (const r of chosen) await uploadCover(r.id, file, batch);
      return batch;
    },
    onSuccess: (batch) => {
      refresh();
      toast.withAction(t("music.organize.coverSet", { count: chosen.length }), {
        label: t("music.organize.undo"),
        onClick: () => void undoBatch(batch).then(refresh),
      });
    },
    onError: (e) => toast.error(errorText(e, t("music.organize.saveFailed"))),
  });

  // Folders, artists and albums of the songs the quick filter shows: an artist whose songs
  // are all identified leaves the list under Unidentified.
  const within = useMemo(() => Object.fromEntries(QUICK.filter((q) => filter[q]).map((q) => [q, true])), [filter]);
  const facets = useQuery({ queryKey: ["organize-facets", within], queryFn: () => getFacets(within), placeholderData: keepPreviousData });
  const effective = useMemo(() => ({ ...filter, q: search.trim() || undefined }), [filter, search]);
  const songs = useInfiniteQuery({
    queryKey: ["organize", effective],
    queryFn: ({ pageParam }) => listOrganize(effective, pageParam),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? null,
  });
  const rows = useMemo(() => (songs.data?.pages ?? []).flatMap((p) => p.items), [songs.data]);
  const total = songs.data?.pages[0]?.total ?? 0;
  const chosen = rows.filter((r) => selected.has(r.id));

  function refresh() {
    qc.invalidateQueries({ queryKey: ["organize"] });
    qc.invalidateQueries({ queryKey: ["organize-facets"] });
    qc.invalidateQueries({ queryKey: ["organize-batches"] });
  }

  /** After an identify: the server fetches the release's cover in the background and
   *  answers before it has it, so the table looks again a little later. */
  function refreshAfterIdentify() {
    refresh();
    for (const ms of [4000, 12000]) setTimeout(refresh, ms);
  }

  const draftCount = Object.keys(drafts).length;
  const save = useMutation({
    mutationFn: () => saveTracks(Object.entries(drafts).map(([id, f]) => ({ id, ...f }))),
    onSuccess: (s) => {
      setDrafts({});
      refresh();
      toast.withAction(t("music.organize.saved", { count: s.updated }), {
        label: t("music.organize.undo"),
        onClick: () => void undoBatch(s.batch_id).then(refresh),
      });
    },
    onError: (e) => toast.error(errorText(e, t("music.organize.saveFailed"))),
  });

  function setDraft(id: string, field: keyof TrackFields, value: unknown) {
    setDrafts((d) => {
      const row = rows.find((r) => r.id === id);
      const next = { ...(d[id] ?? {}) } as Record<string, unknown>;
      if (row && (row[field] ?? null) === (value ?? null)) delete next[field];
      else next[field] = value;
      const out = { ...d };
      if (Object.keys(next).length) out[id] = next as TrackFields;
      else delete out[id];
      return out;
    });
  }

  function pick(next: OrganizeFilter) {
    setFilter(next);
    setSelected(new Set());
  }

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex flex-wrap items-center gap-3 border-b border-border px-4 py-3">
        <h1 className="text-lg font-semibold tracking-tight">{t("music.organize.title")}</h1>
        <SegmentedControl<View>
          size="sm"
          value={view}
          onChange={setView}
          segments={[
            { value: "songs", label: t("music.organize.songs") },
            { value: "history", label: t("music.organize.history") },
          ]}
        />
        <span className="ml-auto text-xs text-muted">{t("music.organize.filesUntouched")}</span>
      </div>

      {view === "history" ? (
        <HistoryView onChanged={refresh} />
      ) : (
        <div className="grid min-h-0 flex-1 grid-cols-1 lg:grid-cols-[15rem_minmax(0,1fr)_22rem]">
          <FiltersPane facets={facets.data} loading={facets.isLoading} filter={filter} onPick={pick} />

          <section className="flex min-h-0 flex-col border-border lg:border-x">
            <div className="flex flex-wrap items-center gap-2 border-b border-border p-2">
              <div className="min-w-[12rem] flex-1">
                <Input className="h-9" value={search} onChange={(e) => setSearch(e.target.value)} placeholder={t("music.organize.search")} aria-label={t("music.organize.search")}
                  trailing={search ? (
                    <button type="button" onClick={() => setSearch("")} aria-label={t("common.action.clear")} title={t("common.action.clear")}
                      className="flex h-6 w-6 items-center justify-center rounded-full text-muted hover:bg-bg-alt hover:text-fg">
                      <X className="h-4 w-4" />
                    </button>
                  ) : undefined} />
              </div>
              <span className="text-xs text-muted">{t("music.organize.count", { shown: rows.length, total })}</span>
              {chosen.length > 0 && (
                <>
                  <Button size="sm" variant="secondary" icon={<Pencil className="h-4 w-4" />} onClick={() => setBulkOpen(true)}>
                    {t("music.organize.editSelected", { count: chosen.length })}
                  </Button>
                  <label className={cn("inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[10px] px-3 text-sm hover:bg-bg-alt", cover.isPending && "opacity-60")}>
                    {cover.isPending ? <Loader2 className="h-4 w-4 animate-spin" /> : <ImageUp className="h-4 w-4" />}
                    {t("music.organize.setCover")}
                    <input
                      type="file"
                      accept="image/*"
                      className="sr-only"
                      disabled={cover.isPending}
                      onChange={(e) => {
                        const file = e.target.files?.[0];
                        e.target.value = "";
                        if (file) cover.mutate(file);
                      }}
                    />
                  </label>
                </>
              )}
              {draftCount > 0 && (
                <>
                  <Button size="sm" variant="ghost" icon={<X className="h-4 w-4" />} onClick={() => setDrafts({})}>
                    {t("music.organize.discard")}
                  </Button>
                  <Button size="sm" icon={<Check className="h-4 w-4" />} loading={save.isPending} onClick={() => save.mutate()}>
                    {t("music.organize.save", { count: draftCount })}
                  </Button>
                </>
              )}
            </div>
            <SongTable
              rows={rows}
              loading={songs.isLoading}
              drafts={drafts}
              selected={selected}
              setSelected={setSelected}
              setDraft={setDraft}
              facets={facets.data}
              filter={filter}
              onFilter={(f) => { setFilter((now) => ({ ...now, ...f })); setSelected(new Set()); }}
              sort={filter.sort}
              desc={!!filter.desc}
              onSort={(s) => setFilter((f) => ({ ...f, sort: s, desc: f.sort === s ? !f.desc : false }))}
            />
            {songs.hasNextPage && (
              <div className="border-t border-border p-2 text-center">
                <Button size="sm" variant="secondary" loading={songs.isFetchingNextPage} onClick={() => songs.fetchNextPage()}>
                  {t("music.organize.more")}
                </Button>
              </div>
            )}
          </section>

          <MusicBrainzPane chosen={chosen} artist={filter.artist} onApplied={refreshAfterIdentify} onArtistRenamed={(name) => setFilter((f) => ({ ...f, artist: name }))} />
        </div>
      )}

      <BulkEditDialog
        open={bulkOpen}
        onOpenChange={setBulkOpen}
        count={chosen.length}
        onApply={(fields) => {
          for (const r of chosen) for (const [k, v] of Object.entries(fields)) setDraft(r.id, k as keyof TrackFields, v);
          setBulkOpen(false);
        }}
      />
    </div>
  );
}

// ── Left: what to show ──────────────────────────────────────────────────────

function FiltersPane({ facets, loading, filter, onPick }: {
  facets?: Awaited<ReturnType<typeof getFacets>>;
  loading: boolean;
  filter: OrganizeFilter;
  onPick: (f: OrganizeFilter) => void;
}) {
  const { t } = useT();
  const tx = loose(t);
  const [artistQuery, setArtistQuery] = useState("");
  const keep = { sort: filter.sort, desc: filter.desc };
  const isAll = !QUICK.some((q) => filter[q]) && !filter.folder && !filter.artist && !filter.album_id;
  if (loading || !facets) return <aside className="p-3"><Skeleton className="h-40" /></aside>;
  const artists = facets.artists.filter((a) => a.name.toLowerCase().includes(artistQuery.toLowerCase())).slice(0, 200);
  return (
    <aside className="scroll-subtle min-h-0 overflow-y-auto p-2 text-sm">
      <FilterItem active={isAll} label={t("music.organize.filter.all")} count={facets.counts.all} onClick={() => onPick(keep)} />
      {QUICK.map((q) => (
        <FilterItem
          key={q}
          active={!!filter[q]}
          label={tx(`music.organize.filter.${camel(q)}`)}
          count={facets.counts[q]}
          onClick={() => onPick({ ...keep, [q]: true })}
        />
      ))}

      <h3 className="mb-1 mt-4 px-2 text-xs font-semibold uppercase tracking-wide text-muted">{t("music.organize.folders")}</h3>
      {facets.folders.map((f) => (
        <FilterItem
          key={f.id ?? "uploads"}
          active={!!f.id && filter.folder === f.id}
          label={f.path ?? t("music.organize.uploads")}
          count={f.tracks}
          onClick={() => f.id && onPick({ ...keep, folder: f.id })}
        />
      ))}

      <h3 className="mb-1 mt-4 px-2 text-xs font-semibold uppercase tracking-wide text-muted">{t("music.organize.artists")}</h3>
      <div className="px-1 pb-1">
        <Input className="h-8" value={artistQuery} onChange={(e) => setArtistQuery(e.target.value)} placeholder={t("music.organize.findArtist")} aria-label={t("music.organize.findArtist")} />
      </div>
      {artists.map((a) => (
        <FilterItem key={a.name} active={filter.artist === a.name} label={a.name} count={a.tracks} onClick={() => onPick({ ...keep, artist: a.name })} />
      ))}

      <h3 className="mb-1 mt-4 px-2 text-xs font-semibold uppercase tracking-wide text-muted">{t("music.organize.albums")}</h3>
      {facets.albums.slice(0, 300).map((a) => (
        <FilterItem key={a.id} active={filter.album_id === a.id} label={a.title} sub={a.artist} count={a.tracks} onClick={() => onPick({ ...keep, album_id: a.id })} />
      ))}
    </aside>
  );
}

function FilterItem({ active, label, sub, count, onClick }: { active: boolean; label: string; sub?: string; count?: number; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn("flex w-full items-center gap-2 rounded-[8px] px-2 py-1 text-left hover:bg-bg-alt", active && "bg-accent/10 text-accent-text")}
    >
      <span className="min-w-0 flex-1">
        <span className="block truncate">{label}</span>
        {sub && <span className="block truncate text-xs text-muted">{sub}</span>}
      </span>
      {count !== undefined && <span className="text-xs tabular-nums text-muted">{count}</span>}
    </button>
  );
}

// ── Middle: the songs ───────────────────────────────────────────────────────

function SongTable({ rows, loading, drafts, selected, setSelected, setDraft, facets, filter, onFilter, sort, desc, onSort }: {
  rows: OrganizeTrack[];
  facets?: Facets;
  filter: OrganizeFilter;
  /** Narrows the list by a column, keeping the rest of the filter. */
  onFilter: (f: Partial<OrganizeFilter>) => void;
  loading: boolean;
  drafts: Drafts;
  selected: Set<string>;
  setSelected: (s: Set<string>) => void;
  setDraft: (id: string, field: keyof TrackFields, value: unknown) => void;
  sort?: string;
  desc: boolean;
  onSort: (s: string) => void;
}) {
  const { t } = useT();
  const tx = loose(t);
  const [editing, setEditing] = useState<{ id: string; key: keyof TrackFields } | null>(null);
  const [anchor, setAnchor] = useState<number | null>(null);
  const [starting, setStarting] = useState<string | null>(null);
  const current = usePlayerStore((s) => (s.track?.kind === "music" ? s.track.trackId : null));
  const playing = usePlayerStore((s) => s.playing);
  if (loading) return <div className="p-3"><Skeleton className="h-64" /></div>;
  if (rows.length === 0) return <p className="p-6 text-center text-sm text-muted">{t("music.organize.empty")}</p>;

  function toggle(i: number, shift: boolean) {
    const next = new Set(selected);
    if (shift && anchor !== null) {
      const [a, b] = [Math.min(anchor, i), Math.max(anchor, i)];
      for (let k = a; k <= b; k++) next.add(rows[k].id);
    } else if (next.has(rows[i].id)) next.delete(rows[i].id);
    else next.add(rows[i].id);
    setAnchor(i);
    setSelected(next);
  }
  const allSelected = rows.every((r) => selected.has(r.id));

  async function listen(id: string) {
    setStarting(id);
    try {
      await playOne(id);
    } catch (e) {
      toast.error(errorText(e, t("music.organize.playFailed")));
    } finally {
      setStarting(null);
    }
  }

  return (
    <div className="scroll-subtle min-h-0 flex-1 overflow-auto">
      <table className="w-full border-collapse text-sm">
        <thead className="sticky top-0 z-10 bg-card">
          <tr className="border-b border-border text-left text-xs text-muted">
            <th className="w-20 px-2 py-1.5">
              <input
                type="checkbox"
                className="h-4 w-4 accent-[var(--accent)]"
                aria-label={t("music.organize.selectAll")}
                checked={allSelected}
                onChange={() => setSelected(allSelected ? new Set() : new Set(rows.map((r) => r.id)))}
              />
            </th>
            {COLUMNS.map((c) => (
              <th key={c.key} className={cn("px-2 py-1.5 font-medium", c.width)}>
                <span className="inline-flex items-center gap-1">
                  {c.sort ? (
                    <button type="button" className="hover:text-fg" onClick={() => onSort(c.sort!)}>
                      {tx(`music.organize.col.${camel(c.key)}`)}{sort === c.sort ? (desc ? " ↓" : " ↑") : ""}
                    </button>
                  ) : tx(`music.organize.col.${camel(c.key)}`)}
                  {c.key === "artist" && facets && (
                    <ColumnFilter
                      column={tx(`music.organize.col.${camel(c.key)}`)}
                      options={facets.artists.map((a) => ({ key: a.name, label: a.name, count: a.tracks }))}
                      active={filter.artist}
                      onPick={(artist) => onFilter({ artist })}
                    />
                  )}
                  {c.key === "album" && facets && (
                    <ColumnFilter
                      column={tx(`music.organize.col.${camel(c.key)}`)}
                      options={facets.albums.map((a) => ({ key: a.id, label: a.title, sub: a.artist, count: a.tracks }))}
                      active={filter.album_id}
                      onPick={(album_id) => onFilter({ album_id })}
                    />
                  )}
                </span>
              </th>
            ))}
            <th className="w-14 px-2 py-1.5 font-medium">
              <button type="button" className="hover:text-fg" onClick={() => onSort("duration")}>
                {t("music.organize.col.length")}{sort === "duration" ? (desc ? " ↓" : " ↑") : ""}
              </button>
            </th>
            <th className="px-2 py-1.5 font-medium">{t("music.organize.col.state")}</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((r, i) => {
            const draft = drafts[r.id] ?? {};
            return (
              <tr
                key={r.id}
                className={cn("group cursor-default border-b border-border/60 hover:bg-bg-alt/60", selected.has(r.id) && "bg-accent/5")}
                onClick={(e) => {
                  // A click on the row selects it; the checkbox, the play button and a cell
                  // being edited handle their own clicks.
                  if ((e.target as HTMLElement).closest("input, button")) return;
                  toggle(i, e.shiftKey);
                }}
              >
                <td className="px-2 py-1">
                  <div className="flex items-center gap-1.5">
                    <input type="checkbox" className="h-4 w-4 accent-[var(--accent)]" aria-label={r.title} checked={selected.has(r.id)} onChange={(e) => toggle(i, (e.nativeEvent as MouseEvent).shiftKey)} />
                    {/* The library rows' control: play and pause over the cover,
                        shown on hover and kept visible for the song playing. */}
                    <div className="relative shrink-0">
                      <Cover kind="music" src={r.has_cover ? `/api/v1/music/tracks/${r.id}/cover` : null} alt="" aspect="square" className="h-8 w-8 rounded-md" />
                      <button
                        type="button"
                        onClick={() => void listen(r.id)}
                        disabled={starting !== null}
                        aria-label={current === r.id && playing ? t("library.card.pause", { title: r.title }) : t("library.card.play", { title: r.title })}
                        className={cn(
                          "absolute inset-0 flex items-center justify-center rounded-md bg-black/60 text-white transition-opacity",
                          "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                          current === r.id || starting === r.id ? "opacity-100" : "opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
                        )}
                      >
                        {starting === r.id ? <Loader2 className="h-4 w-4 animate-spin" />
                          : current === r.id && playing ? <Pause className="h-4 w-4 fill-current" />
                          : <Play className="h-4 w-4 fill-current" />}
                      </button>
                    </div>
                  </div>
                </td>
                {COLUMNS.map((c) => {
                  const key = c.key as keyof TrackFields;
                  const changed = c.editable && key in draft;
                  const value = changed ? (draft as Record<string, unknown>)[key] : r[c.key];
                  const isEditing = editing?.id === r.id && editing.key === key;
                  return (
                    <td
                      key={c.key}
                      className={cn("max-w-[18rem] px-2 py-1", changed && "bg-warning/12", c.editable && "cursor-text")}
                      onDoubleClick={() => c.editable && setEditing({ id: r.id, key })}
                    >
                      {isEditing ? (
                        <CellEditor
                          value={value}
                          numeric={!!c.numeric}
                          onDone={(v) => {
                            setEditing(null);
                            if (v !== undefined) setDraft(r.id, key, v);
                          }}
                        />
                      ) : (
                        <span
                          className={cn("block truncate", c.key === "path" && "text-xs text-muted", c.editable && "rounded px-0.5 focus:outline focus:outline-accent")}
                          tabIndex={c.editable ? 0 : undefined}
                          onKeyDown={(e) => { if (c.editable && (e.key === "Enter" || e.key === "F2")) setEditing({ id: r.id, key }); }}
                          title={value == null ? "" : String(value)}
                        >
                          {value == null || value === "" ? <span className="text-muted/60">—</span> : String(value)}
                        </span>
                      )}
                    </td>
                  );
                })}
                <td className="px-2 py-1 text-xs tabular-nums text-muted">{clock(r.duration_secs)}</td>
                <td className="px-2 py-1">
                  <div className="flex gap-1 whitespace-nowrap">
                    {r.identity ? <Pill tone="success">MB</Pill> : null}
                    {r.edited ? <Pill tone="accent">{t("music.organize.state.edited")}</Pill> : null}
                    {!r.has_cover ? <Pill>{t("music.organize.state.noCover")}</Pill> : null}
                  </div>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** A column's filter: the values the library has, with counts, to search and pick. */
function ColumnFilter({ column, options, active, onPick }: {
  column: string;
  options: { key: string; label: string; sub?: string; count: number }[];
  active?: string;
  onPick: (key: string | undefined) => void;
}) {
  const { t } = useT();
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState("");
  const needle = q.trim().toLowerCase();
  const shown = options.filter((o) => !needle || o.label.toLowerCase().includes(needle) || o.sub?.toLowerCase().includes(needle)).slice(0, 300);
  const current = options.find((o) => o.key === active);
  function pick(key: string | undefined) {
    onPick(key);
    setOpen(false);
    setQ("");
  }
  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger asChild>
        <button type="button" aria-label={t("music.organize.filterColumn", { column })} title={current ? current.label : t("music.organize.filterColumn", { column })}
          className={cn("flex h-5 w-5 items-center justify-center rounded hover:bg-bg-alt hover:text-fg", active && "bg-accent/15 text-accent-text")}>
          <ListFilter className="h-3.5 w-3.5" />
        </button>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content align="start" sideOffset={6}
          className="z-[60] flex max-h-96 w-72 flex-col rounded-card border border-border bg-card p-2 text-sm font-normal shadow-pop animate-pop-in">
          <Input autoFocus className="h-8" value={q} onChange={(e) => setQ(e.target.value)} placeholder={t("music.organize.filterSearch", { column })} aria-label={t("music.organize.filterSearch", { column })} />
          <div className="scroll-subtle mt-1 min-h-0 flex-1 overflow-y-auto">
            {active && (
              <button type="button" onClick={() => pick(undefined)} className="flex w-full items-center gap-2 rounded-[8px] px-2 py-1 text-left text-accent-text hover:bg-bg-alt">
                <X className="h-3.5 w-3.5" />{t("music.organize.filterClear")}
              </button>
            )}
            {shown.map((o) => (
              <FilterItem key={o.key} active={o.key === active} label={o.label} sub={o.sub} count={o.count} onClick={() => pick(o.key)} />
            ))}
            {shown.length === 0 && <p className="px-2 py-1 text-xs text-muted">{t("music.organize.filterNone")}</p>}
          </div>
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

function CellEditor({ value, numeric, onDone }: { value: unknown; numeric: boolean; onDone: (v: unknown) => void }) {
  const [text, setText] = useState(value == null ? "" : String(value));
  function commit() {
    const s = text.trim();
    if (numeric) {
      if (s === "") return onDone(null);
      const n = Number.parseInt(s, 10);
      return onDone(Number.isFinite(n) && n > 0 ? n : undefined);
    }
    onDone(s === "" ? null : s);
  }
  return (
    <input
      autoFocus
      className="h-7 w-full rounded border border-accent bg-card px-1 text-sm outline-none"
      value={text}
      inputMode={numeric ? "numeric" : undefined}
      onChange={(e) => setText(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") commit();
        if (e.key === "Escape") onDone(undefined);
      }}
    />
  );
}

function BulkEditDialog({ open, onOpenChange, count, onApply }: {
  open: boolean;
  onOpenChange: (o: boolean) => void;
  count: number;
  onApply: (fields: TrackFields) => void;
}) {
  const { t } = useT();
  const tx = loose(t);
  const fields = EDITABLE.filter((f) => f !== "title" && f !== "track_number");
  const [on, setOn] = useState<Record<string, boolean>>({});
  const [values, setValues] = useState<Record<string, string>>({});
  function apply() {
    const out: Record<string, unknown> = {};
    for (const f of fields) {
      if (!on[f]) continue;
      const v = (values[f] ?? "").trim();
      out[f] = f === "disc_number" ? (v ? Number.parseInt(v, 10) || null : null) : v || null;
    }
    onApply(out as TrackFields);
    setOn({});
    setValues({});
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        title={t("music.organize.bulkTitle", { count })}
        description={t("music.organize.bulkHint")}
        footer={
          <>
            <Button variant="ghost" onClick={() => onOpenChange(false)}>{t("common.action.cancel")}</Button>
            <Button onClick={apply} disabled={!Object.values(on).some(Boolean)}>{t("music.organize.bulkApply")}</Button>
          </>
        }
      >
        <div className="space-y-2">
          {fields.map((f) => (
            <label key={f} className="flex items-center gap-3 text-sm">
              <input type="checkbox" checked={!!on[f]} onChange={(e) => setOn((o) => ({ ...o, [f]: e.target.checked }))} />
              <span className="w-28 shrink-0">{tx(`music.organize.col.${camel(f)}`)}</span>
              <div className="flex-1">
                <Input
                  className="h-9"
                  value={values[f] ?? ""}
                  disabled={!on[f]}
                  inputMode={f === "disc_number" ? "numeric" : undefined}
                  placeholder={on[f] ? t("music.organize.bulkEmptyClears") : ""}
                  onChange={(e) => setValues((v) => ({ ...v, [f]: e.target.value }))}
                  aria-label={tx(`music.organize.col.${camel(f)}`)}
                />
              </div>
            </label>
          ))}
        </div>
      </DialogContent>
    </Dialog>
  );
}

// ── Right: MusicBrainz ──────────────────────────────────────────────────────

function MusicBrainzPane({ chosen, artist, onApplied, onArtistRenamed }: {
  chosen: OrganizeTrack[];
  /** The album artist the list is narrowed to: with nothing selected, its card. */
  artist?: string;
  onApplied: () => void;
  onArtistRenamed: (name: string) => void;
}) {
  const { t } = useT();
  const { features } = useServerFeatures();
  if (!features.music_identify) {
    return <aside className="p-4 text-sm text-muted">{t("music.organize.mb.unavailable")}</aside>;
  }
  return (
    <aside className="scroll-subtle min-h-0 overflow-y-auto p-3 text-sm">
      <h2 className="mb-2 font-semibold">MusicBrainz</h2>
      {chosen.length === 0 && artist ? (
        <ArtistCard key={artist} name={artist} onChanged={(name) => { onArtistRenamed(name); onApplied(); }} />
      ) : chosen.length === 0 ? (
        <p className="text-muted">{t("music.organize.mb.pick")}</p>
      ) : chosen.length === 1 ? (
        <OneSong key={chosen[0].id} song={chosen[0]} onApplied={onApplied} />
      ) : (
        <ManySongs key={chosen.map((c) => c.id).join()} songs={chosen} onApplied={onApplied} />
      )}
    </aside>
  );
}

/** The year a candidate first came out, else its release's. */
function firstYear(c: RecordingCandidate): number | null {
  const y = c.first_release_date ? Number(c.first_release_date.slice(0, 4)) : NaN;
  return Number.isFinite(y) ? y : c.year ?? null;
}

/** What kind of release a candidate is on, when it is not a plain album. */
function releaseKinds(c: RecordingCandidate): string[] {
  const kinds = (c.secondary_types ?? []).map((k) => k.toLowerCase());
  const primary = c.release_type?.toLowerCase();
  if (primary && primary !== "album") kinds.unshift(primary === "broadcast" ? "other" : primary);
  return kinds;
}

const KNOWN_KINDS = ["single", "ep", "live", "compilation", "soundtrack", "remix", "demo", "other"];

/** Two album names the same once brackets ("(Disc 2)", "[Deluxe]"), case and
 *  punctuation are set aside, or one the start of the other ("… Live"). */
function sameAlbum(a: string, b: string): boolean {
  const norm = (x: string) => x.toLowerCase().replace(/[([{].*$/, "").replace(/[^\p{L}\p{N}]+/gu, " ").trim();
  const [x, y] = [norm(a), norm(b)];
  return !!x && !!y && (x === y || x.startsWith(y) || y.startsWith(x));
}

/** Seconds a candidate is off the song's length, signed; null when either lacks one. */
function lengthOff(song: OrganizeTrack, c: RecordingCandidate): number | null {
  if (!song.duration_secs || !c.duration_ms) return null;
  return Math.round(c.duration_ms / 1000 - song.duration_secs);
}

function OneSong({ song, onApplied }: { song: OrganizeTrack; onApplied: () => void }) {
  const { t } = useT();
  const tx = loose(t);
  const [title, setTitle] = useState(song.title);
  const [artist, setArtist] = useState(song.artist ?? "");
  const [album, setAlbum] = useState(song.album ?? "");
  const [year, setYear] = useState(song.year?.slice(0, 4) ?? "");
  const [link, setLink] = useState("");
  const [open, setOpen] = useState<RecordingCandidate | null>(null);
  const [lastAlbum, setLastAlbum] = useState("");
  const { features } = useServerFeatures();
  // What the list shows: the last search by words, or the last match by sound.
  const [results, setResults] = useState<{ items: RecordingCandidate[]; bySound: boolean; generic?: boolean } | null>(null);
  const search = useMutation({
    mutationFn: () => {
      setLastAlbum(album.trim());
      const y = Number(year.trim());
      return searchRecordings(song.id, {
        title: title.trim() || undefined,
        artist: artist.trim() || undefined,
        album: album.trim() || undefined,
        year: year.trim() && Number.isInteger(y) ? y : undefined,
      });
    },
    onSuccess: (r) => { setResults({ items: r.items, bySound: false, generic: r.generic_title }); setOpen(null); },
    onError: (e) => toast.error(errorText(e, t("music.organize.mb.failed"))),
  });
  const sound = useMutation({
    mutationFn: () => soundRecordings(song.id),
    onSuccess: (items) => { setResults({ items, bySound: true }); setOpen(null); },
    onError: (e) => {
      const body = (e as { response?: { data?: unknown } })?.response?.data;
      const noPrint = JSON.stringify(body ?? {}).includes("no_fingerprint");
      toast.error(noPrint ? t("music.organize.mb.noFingerprint") : errorText(e, t("music.organize.mb.failed")));
    },
  });
  const apply = useMutation({
    mutationFn: (c: { recording: string; release?: string | null }) => identifyTrack(song.id, c.recording, c.release),
    onSuccess: () => { toast.success(t("music.organize.mb.identified")); setOpen(null); onApplied(); },
    onError: (e) => toast.error(errorText(e, t("music.organize.mb.failed"))),
  });
  const found = results?.items ?? [];
  const bySound = results?.bySound ?? false;
  // The first is marked the best match when it fits well (70 % or more), its length
  // agrees with the song's, and its album with the one typed, if any.
  const close = (c: RecordingCandidate) => { const d = lengthOff(song, c); return d !== null && Math.abs(d) <= 3; };
  const albumFits = (c: RecordingCandidate) => bySound || !lastAlbum || sameAlbum(lastAlbum, c.album ?? "");
  // "Track 03" names nothing: a search by it finds only other "Track 03"s.
  const generic = bySound ? false : results ? !!results.generic : isGenericTitle(title);
  const best = !generic && found.length > 0 && (found[0].match_percent ?? 100) >= 70 && close(found[0]) && albumFits(found[0]) ? found[0] : null;
  // A search whose best is under 30 % found nothing worth taking.
  const top = Math.max(0, ...found.map((c) => c.match_percent ?? 0));
  const weak = !generic && results !== null && !bySound && (found.length === 0 || top < 30);
  const canSound = !!features.identify_by_sound;
  const songCover = song.has_cover ? `/api/v1/music/tracks/${song.id}/cover` : null;
  return (
    <div className="space-y-3">
      <SongCard song={song} cover={songCover} />
      <p className="text-xs text-muted">{t("music.organize.mb.findHint")}</p>
      <form className="space-y-2" onSubmit={(e) => { e.preventDefault(); search.mutate(); }}>
        <Input className="h-9" value={title} onChange={(e) => setTitle(e.target.value)} placeholder={t("music.organize.col.title")} aria-label={t("music.organize.col.title")} />
        <Input className="h-9" value={artist} onChange={(e) => setArtist(e.target.value)} placeholder={t("music.organize.col.artist")} aria-label={t("music.organize.col.artist")} />
        <Input className="h-9" value={album} onChange={(e) => setAlbum(e.target.value)} placeholder={t("music.organize.col.album")} aria-label={t("music.organize.col.album")} />
        <div className="flex items-center gap-2">
          <div className="w-24"><Input className="h-9" inputMode="numeric" value={year} onChange={(e) => setYear(e.target.value)} placeholder={t("music.organize.col.year")} aria-label={t("music.organize.col.year")} /></div>
          {song.duration_secs ? <span className="text-xs text-muted">{t("music.organize.mb.lengthAuto", { length: clock(song.duration_secs) })}</span> : null}
        </div>
        <div className="flex flex-wrap gap-2">
          {/* The panel's main action: the one button that should catch the eye. */}
          <Button type="submit" icon={<Search className="h-4 w-4" />} loading={search.isPending} disabled={!title.trim() && !artist.trim() && !album.trim()}>
            {t("music.organize.mb.search")}
          </Button>
          {canSound && (
            <Button type="button" variant="secondary" icon={<AudioLines className="h-4 w-4" />} loading={sound.isPending}
              title={t("music.organize.mb.bySoundHint")} onClick={() => sound.mutate()}>
              {t("music.organize.mb.bySound")}
            </Button>
          )}
        </div>
        <p className="text-xs text-muted">{t("music.organize.mb.ownWords")}</p>
      </form>
      <form className="flex gap-2" onSubmit={(e) => { e.preventDefault(); if (link.trim()) apply.mutate({ recording: link.trim() }); }}>
        <div className="flex-1"><Input className="h-9" value={link} onChange={(e) => setLink(e.target.value)} placeholder={t("music.organize.mb.link")} aria-label={t("music.organize.mb.link")} /></div>
        <Button type="submit" size="sm" variant="secondary" disabled={!link.trim()}>{t("music.organize.mb.use")}</Button>
      </form>
      {generic && (
        <div className="rounded-card border border-warning/40 bg-warning/10 p-2 text-xs">
          <p>{t(canSound ? "music.organize.mb.genericTitle" : "music.organize.mb.genericTitleNoSound", { title: title.trim() || song.title })}</p>
          {canSound && (
            <Button type="button" size="sm" className="mt-2" icon={<AudioLines className="h-4 w-4" />} loading={sound.isPending} onClick={() => sound.mutate()}>
              {t("music.organize.mb.bySound")}
            </Button>
          )}
        </div>
      )}
      {weak && (
        <div className="rounded-card border border-warning/40 bg-warning/10 p-2 text-xs">
          <p>{found.length === 0 ? t("music.organize.mb.nothing") : canSound ? t("music.organize.mb.lowMatch", { percent: top }) : t("music.organize.mb.lowMatchNoSound", { percent: top })}</p>
          {canSound && (
            <Button type="button" size="sm" className="mt-2" icon={<AudioLines className="h-4 w-4" />} loading={sound.isPending} onClick={() => sound.mutate()}>
              {t("music.organize.mb.bySound")}
            </Button>
          )}
        </div>
      )}
      {bySound && <p className="text-xs font-medium">{found.length === 0 ? t("music.organize.mb.nothingSound") : t("music.organize.mb.soundResults")}</p>}
      <ul className="space-y-1">
        {found.map((c) => {
          const off = lengthOff(song, c);
          const y = firstYear(c);
          return (
            <li key={`${c.mb_recording_id}/${c.mb_release_id ?? ""}`} className={cn("rounded-card border", c === best ? "border-accent" : "border-border")}>
              <button type="button" className="flex w-full items-center gap-2 px-2 py-1.5 text-left hover:bg-bg-alt" onClick={() => setOpen(open === c ? null : c)}>
                <CoverArchiveThumb release={c.mb_release_id} size={36} />
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-1.5">
                    <span className="truncate">{c.title}</span>
                    {c.match_percent != null && (
                      <span title={t("music.organize.mb.percentHint")}
                        className={cn("shrink-0 rounded px-1 text-xs font-medium tabular-nums",
                          c.match_percent >= 80 ? "bg-success/15 text-success-text" : c.match_percent < 50 ? "bg-warning/15 text-warning" : "bg-bg-alt text-muted")}>
                        {t("music.organize.mb.percent", { percent: c.match_percent })}
                      </span>
                    )}
                    {c === best && <Pill tone="accent">{t("music.organize.mb.best")}</Pill>}
                    {releaseKinds(c).map((k) => (
                      <Pill key={k} tone={k === "live" ? "warning" : "neutral"}>{KNOWN_KINDS.includes(k) ? tx(`music.organize.mb.type.${k}`) : k}</Pill>
                    ))}
                  </span>
                  <span className="block truncate text-xs text-muted">{[c.artist, c.album].filter(Boolean).join(" · ")}</span>
                  <span className="block text-xs tabular-nums text-muted">
                    {[y, c.duration_ms ? clock(c.duration_ms / 1000) : null].filter(Boolean).join(" · ")}
                    {off !== null && (
                      <span className={cn("ml-1 tabular-nums", Math.abs(off) <= 3 ? "text-success-text" : Math.abs(off) > 10 ? "text-warning" : "")}>
                        ({off > 0 ? "+" : off < 0 ? "−" : "±"}{Math.abs(off)} s)
                      </span>
                    )}
                  </span>
                </span>
              </button>
              {open === c && (
                <CandidateDetail song={song} candidate={c} songCover={songCover} applying={apply.isPending}
                  onUse={(release) => apply.mutate({ recording: c.mb_recording_id, release })} />
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** The file's album names an edition of `title` ("21 (Deluxe Edition)" for "21"). */
function keepsAlbum(file: string | null | undefined, title: string | null | undefined): boolean {
  return !!file && !!title && /[([]/.test(file) && sameAlbum(file, title) && file.trim().toLowerCase() !== title.trim().toLowerCase();
}

/** Whether a release puts the recording where the file says it is. */
function sameSpot(song: OrganizeTrack, r: RecordingRelease): boolean {
  // A file with no disc number ("Bonus CD" in the album, nothing in the tag) can be on any disc.
  return song.track_number != null && song.track_number === r.position && (song.disc_number == null || song.disc_number === r.disc);
}

/** A candidate opened: which of its releases, both covers, the fields side by side, Use. */
function CandidateDetail({ song, candidate: c, songCover, applying, onUse }: {
  song: OrganizeTrack;
  candidate: RecordingCandidate;
  songCover: string | null;
  applying: boolean;
  onUse: (release: string | null) => void;
}) {
  const { t } = useT();
  const tx = loose(t);
  const releases = useQuery({ queryKey: ["recording-releases", c.mb_recording_id], queryFn: () => recordingReleases(c.mb_recording_id), staleTime: 300_000 });
  // The file's own release first: where its number and album agree, else the candidate's.
  const fits = (r: RecordingRelease) => sameSpot(song, r) && sameAlbum(song.album ?? "", r.title);
  const list = [...(releases.data ?? [])].sort((a, b) => Number(fits(b)) - Number(fits(a)));
  const initial = list.find(fits)?.mb_release_id ?? c.mb_release_id ?? list[0]?.mb_release_id ?? null;
  const [picked, setPicked] = useState<string | null>(null);
  const [all, setAll] = useState(false);
  const chosenId = picked ?? initial;
  const chosen = list.find((r) => r.mb_release_id === chosenId);
  const shown = all || list.length <= 5 ? list : [...list.slice(0, 5), ...list.slice(5).filter((r) => r.mb_release_id === chosenId)];
  const y = firstYear(c);
  return (
    <div className="space-y-2 border-t border-border p-2">
      {list.length > 1 && (
        <div className="space-y-1">
          <p className="text-xs font-medium">{t("music.organize.mb.releases", { count: list.length })}</p>
          <p className="text-xs text-muted">{t("music.organize.mb.releasesHint")}</p>
          <ul className="space-y-1">
            {shown.map((r) => {
              const off = song.duration_secs && r.duration_ms ? Math.round(r.duration_ms / 1000 - song.duration_secs) : null;
              const kinds = [...(r.status && r.status !== "Official" ? [r.status.toLowerCase()] : []), ...(r.secondary_types ?? []).map((k) => k.toLowerCase())];
              return (
                <li key={`${r.mb_release_id}/${r.disc}/${r.position}`}>
                  <button type="button" onClick={() => setPicked(r.mb_release_id)}
                    className={cn("flex w-full items-center gap-2 rounded-md border px-2 py-1 text-left text-xs hover:bg-bg-alt",
                      r.mb_release_id === chosenId ? "border-accent bg-bg-alt" : "border-transparent")}>
                    <CoverArchiveThumb release={r.mb_release_id} size={28} />
                    <span className="min-w-0 flex-1">
                      <span className="flex flex-wrap items-center gap-1">
                        <span className="font-medium">{r.title}</span>
                        {r.disambiguation && <span className="text-muted">({r.disambiguation})</span>}
                        {fits(r) && <Pill tone="success">{t("music.organize.mb.matchesFile")}</Pill>}
                        {kinds.map((k) => (
                          <Pill key={k} tone={k === "bootleg" || k === "live" ? "warning" : "neutral"}>
                            {k === "bootleg" ? t("music.organize.mb.status.bootleg") : KNOWN_KINDS.includes(k) ? tx(`music.organize.mb.type.${k}`) : k}
                          </Pill>
                        ))}
                      </span>
                      <span className="block text-muted">
                        {[r.country, r.date, (r.formats ?? []).join(" + "), t("music.organize.mb.position", { disc: r.disc, track: r.position })].filter(Boolean).join(" · ")}
                        {off !== null && <span className={cn("ml-1 tabular-nums", Math.abs(off) <= 3 ? "text-success-text" : Math.abs(off) > 10 ? "text-warning" : "")}>({off > 0 ? "+" : off < 0 ? "−" : "±"}{Math.abs(off)} s)</span>}
                      </span>
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
          {!all && list.length > 5 && (
            <button type="button" className="text-xs text-accent hover:underline" onClick={() => setAll(true)}>{t("music.organize.mb.showAll", { count: list.length })}</button>
          )}
        </div>
      )}
      <div className="flex items-center gap-2 text-xs text-muted">
        <span className="w-16">{t("music.organize.mb.cover")}</span>
        <Cover kind="music" src={songCover} alt="" aspect="square" className="h-12 w-12 rounded-md" />
        <span aria-hidden>→</span>
        <CoverArchiveThumb release={chosenId} group={chosen?.mb_release_group_id} size={48} />
      </div>
      <Compare
        rows={[
          ["title", song.title, c.title],
          ["artist", song.artist, c.artist],
          // An album the file names as an edition of this one keeps its name (as the server does).
          ["album", song.album, keepsAlbum(song.album, chosen?.title ?? c.album) ? song.album : chosen?.title ?? c.album],
          ["year", song.year?.slice(0, 4), y],
          // Editions often share a title: what tells the one chosen apart.
          ["release", null, chosen ? [chosen.disambiguation, chosen.country, chosen.date, (chosen.formats ?? []).join(" + ")].filter(Boolean).join(" · ") : null],
          ["disc_number", song.disc_number, chosen?.disc ?? null],
          ["track_number", song.track_number, chosen?.position ?? c.track_number],
          // Only to compare: the length stays the file's.
          ["length", clock(song.duration_secs), c.duration_ms ? clock(c.duration_ms / 1000) : null, "info"],
        ]}
      />
      <p className="text-xs text-muted">{t("music.organize.mb.libraryOnly")}</p>
      <div className="flex items-center gap-3">
        <Button size="sm" icon={<Check className="h-4 w-4" />} loading={applying} onClick={() => onUse(chosenId)}>
          {t("music.organize.mb.use")}
        </Button>
        <a className="text-xs text-accent hover:underline" target="_blank" rel="noreferrer" href={`https://musicbrainz.org/recording/${c.mb_recording_id}`}>
          {t("music.organize.mb.openMb")}
        </a>
      </div>
    </div>
  );
}

/** The selected song as it is now: its cover with play, its year and length. */
function SongCard({ song, cover }: { song: OrganizeTrack; cover: string | null }) {
  const { t } = useT();
  const [starting, setStarting] = useState(false);
  const current = usePlayerStore((s) => (s.track?.kind === "music" ? s.track.trackId : null));
  const playing = usePlayerStore((s) => s.playing);
  const mine = current === song.id && playing;
  async function listen() {
    setStarting(true);
    try {
      await playOne(song.id);
    } catch (e) {
      toast.error(errorText(e, t("music.organize.playFailed")));
    } finally {
      setStarting(false);
    }
  }
  return (
    <div className="rounded-card border border-border p-2">
      <p className="mb-1.5 text-xs font-medium uppercase tracking-wide text-muted">{t("music.organize.mb.yourSong")}</p>
      <div className="flex items-center gap-3">
        <div className="relative shrink-0">
          <Cover kind="music" src={cover} alt="" aspect="square" className="h-16 w-16 rounded-md" />
          <button
            type="button"
            onClick={() => void listen()}
            disabled={starting}
            aria-label={mine ? t("library.card.pause", { title: song.title }) : t("library.card.play", { title: song.title })}
            className="absolute inset-0 flex items-center justify-center rounded-md bg-black/40 text-white hover:bg-black/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
          >
            {starting ? <Loader2 className="h-5 w-5 animate-spin" /> : mine ? <Pause className="h-5 w-5 fill-current" /> : <Play className="h-5 w-5 fill-current" />}
          </button>
        </div>
        <div className="min-w-0 flex-1">
          <p className="truncate font-medium">{song.title}</p>
          <p className="truncate text-xs text-muted">{[song.artist, song.album].filter(Boolean).join(" · ") || "—"}</p>
          <p className="text-xs tabular-nums text-muted">{[song.year?.slice(0, 4), song.duration_secs ? clock(song.duration_secs) : null].filter(Boolean).join(" · ") || "—"}</p>
        </div>
      </div>
    </div>
  );
}

/** Field by field, Picard's way: the same in grey, what would change marked. */
/** A row whose MusicBrainz value is only shown, never written: the length is the file's. */
type CompareRow = [string, unknown, unknown] | [string, unknown, unknown, "info"];

function Compare({ rows }: { rows: CompareRow[] }) {
  const { t } = useT();
  const tx = loose(t);
  const show = (v: unknown) => (v == null || v === "" ? "—" : String(v));
  return (
    <table className="w-full text-xs">
      <thead>
        <tr className="text-left text-muted">
          <th className="pb-1 font-medium" />
          <th className="pb-1 font-medium">{t("music.organize.mb.now")}</th>
          <th className="pb-1 font-medium">MusicBrainz</th>
        </tr>
      </thead>
      <tbody>
        {rows.map(([key, now, mb, info]) => {
          const same = show(now).toLowerCase() === show(mb).toLowerCase();
          return (
            <tr key={key}>
              <td className="pr-2 text-muted">{tx(`music.organize.col.${camel(key)}`)}</td>
              <td className={cn("pr-2", !info && !same && "text-muted line-through")}>{show(now)}</td>
              <td className={cn(info || same ? "text-muted" : "font-medium text-success-text")} title={info ? t("music.organize.mb.lengthKept") : undefined}>
                {show(mb)}{info && !same ? ` · ${t("music.organize.mb.lengthKeptShort")}` : ""}
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

function ManySongs({ songs, onApplied }: { songs: OrganizeTrack[]; onApplied: () => void }) {
  const { t } = useT();
  const common = (k: "album" | "album_artist" | "artist") => {
    const counts = new Map<string, number>();
    for (const s of songs) if (s[k]) counts.set(s[k]!, (counts.get(s[k]!) ?? 0) + 1);
    return [...counts.entries()].sort((a, b) => b[1] - a[1])[0]?.[0] ?? "";
  };
  const [album, setAlbum] = useState(common("album"));
  // "Various Artists" on songs that are all one artist's (a tagger's guess for an EP or
  // a live set) would search a compilation: the artist they share is the better start.
  const [artist, setArtist] = useState(() => {
    const albumArtist = common("album_artist");
    const artist = common("artist");
    const oneArtist = !!artist && songs.every((s) => s.artist === artist);
    return albumArtist && !(oneArtist && /^various( artists)?$/i.test(albumArtist.trim())) ? albumArtist : artist;
  });
  const [chosen, setChosen] = useState<ReleaseCandidate | null>(null);
  const search = useMutation({
    mutationFn: () => searchReleases(songs.map((s) => s.id), { album: album.trim() || undefined, artist: artist.trim() || undefined }),
    onSuccess: (r) => setChosen(r[0] ?? null),
    onError: (e) => toast.error(errorText(e, t("music.organize.mb.failed"))),
  });
  // An empty field is left as it is, not cleared: clearing stays in "Edit selected".
  const typed = { album: album.trim(), album_artist: artist.trim() };
  const set = useMutation({
    mutationFn: () => {
      const fields: TrackFields = {};
      if (typed.album) fields.album = typed.album;
      if (typed.album_artist) fields.album_artist = typed.album_artist;
      return saveTracks(songs.map((s) => ({ id: s.id, ...fields })));
    },
    onSuccess: (s) => {
      onApplied();
      toast.withAction(t("music.organize.saved", { count: s.updated }), {
        label: t("music.organize.undo"),
        onClick: () => void undoBatch(s.batch_id).then(onApplied),
      });
    },
    onError: (e) => toast.error(errorText(e, t("music.organize.saveFailed"))),
  });
  if (songs.length > 100) return <p className="text-muted">{t("music.organize.mb.tooMany")}</p>;
  return (
    <div className="space-y-3">
      <p className="text-xs text-muted">{t("music.organize.mb.manyHint", { count: songs.length })}</p>
      <form className="space-y-2" onSubmit={(e) => { e.preventDefault(); search.mutate(); }}>
        <Input className="h-9" value={album} onChange={(e) => setAlbum(e.target.value)} placeholder={t("music.organize.col.album")} aria-label={t("music.organize.col.album")} />
        <Input className="h-9" value={artist} onChange={(e) => setArtist(e.target.value)} placeholder={t("music.organize.col.albumArtist")} aria-label={t("music.organize.col.albumArtist")} />
        <div className="flex flex-wrap gap-2">
          <Button type="submit" size="sm" variant="secondary" icon={<Search className="h-4 w-4" />} loading={search.isPending}>
            {t("music.organize.mb.findRelease")}
          </Button>
          <Button type="button" size="sm" variant="ghost" icon={<Pencil className="h-4 w-4" />} loading={set.isPending}
            disabled={!typed.album && !typed.album_artist} onClick={() => set.mutate()}>
            {t("music.organize.mb.setForAll")}
          </Button>
        </div>
      </form>
      {search.data && search.data.length === 0 && <p className="text-xs text-muted">{t("music.organize.mb.nothing")}</p>}
      {(search.data ?? []).length > 0 && (
        <ul className="space-y-1">
          {(search.data ?? []).map((r) => (
            <li key={r.mb_release_id}>
              <button
                type="button"
                onClick={() => setChosen(r)}
                className={cn("flex w-full items-center gap-2 rounded-card border border-border px-2 py-1.5 text-left hover:bg-bg-alt", chosen === r && "border-accent bg-accent/5")}
              >
                <CoverArchiveThumb release={r.mb_release_id} group={r.mb_release_group_id} size={44} />
                <span className="min-w-0 flex-1">
                  <span className="block truncate">{r.title}{r.year ? ` (${r.year})` : ""}</span>
                  <span className="block truncate text-xs text-muted">
                    {[r.artist, t("music.organize.mb.tracks", { tracks: r.track_count, matched: r.matched }), ...r.secondary_types].filter(Boolean).join(" · ")}
                  </span>
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {chosen && <ReleasePairs key={chosen.mb_release_id} release={chosen} songs={songs} onApplied={onApplied} />}
    </div>
  );
}

/** A track a song is paired with. Kept by recording, so choosing another edition
 *  keeps the pair where that edition has the same recording, or the same title. */
type Picked = { mb_recording_id: string; title: string; disc: number; position: number };

const normTitle = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, "");
const trackKey = (o: { disc: number; position: number }) => `${o.disc}:${o.position}`;

/** Where `picked` is in `list`: the same recording, else the same title, else nowhere. */
function resolvePick<T extends Picked>(picked: Picked | null | undefined, list: T[]): T | undefined {
  if (!picked) return undefined;
  return list.find((o) => o.mb_recording_id === picked.mb_recording_id && o.disc === picked.disc && o.position === picked.position)
    ?? list.find((o) => o.mb_recording_id === picked.mb_recording_id)
    ?? list.find((o) => normTitle(o.title) === normTitle(picked.title));
}

/** Which song is which track of the release: every track of the chosen edition
 *  can be picked, a pair can be changed or skipped, and what looks wrong (another
 *  length, one track twice) is said before applying. */
function ReleasePairs({ release, songs, onApplied }: { release: ReleaseCandidate; songs: OrganizeTrack[]; onApplied: () => void }) {
  const { t } = useT();
  // `null` is skipped on purpose; absent is "not paired".
  const [picks, setPicks] = useState<Record<string, Picked | null>>(() =>
    Object.fromEntries(release.tracks.map((m) => [m.track_id, { mb_recording_id: m.mb_recording_id, title: m.title, disc: m.disc, position: m.position }])),
  );
  const [cover, setCover] = useState(true);
  const [genre, setGenre] = useState(false);
  // The album's editions (country, format, year): the releases of its group that one
  // of the matched recordings is on.
  const [edition, setEdition] = useState(release.mb_release_id);
  const [allEditions, setAllEditions] = useState(false);
  const probe = release.tracks[0]?.mb_recording_id;
  const onIt = useQuery({ queryKey: ["recording-releases", probe], queryFn: () => recordingReleases(probe!), enabled: !!probe, staleTime: 300_000 });
  const editions = useMemo(() => {
    const seen = new Map<string, RecordingRelease>();
    for (const r of onIt.data ?? []) if (r.mb_release_group_id === release.mb_release_group_id && !seen.has(r.mb_release_id)) seen.set(r.mb_release_id, r);
    const rank = (r: RecordingRelease) => (r.mb_release_id === release.mb_release_id ? 0 : r.track_count === release.track_count ? 1 : 2);
    return [...seen.values()].sort((a, b) => rank(a) - rank(b) || (a.date ?? "9").localeCompare(b.date ?? "9"));
  }, [onIt.data, release]);
  const shownEditions = allEditions || editions.length <= 5 ? editions : [...editions.slice(0, 5), ...editions.slice(5).filter((r) => r.mb_release_id === edition)];
  // Every track of the chosen edition; a server or metadata service without them
  // offers only the tracks the search matched, as before.
  const tracklist = useQuery({ queryKey: ["release-tracks", edition], queryFn: () => releaseTracks(edition), staleTime: 300_000 });
  const full: ReleaseTrack[] | null = tracklist.data ?? null;
  const options: (Picked & { number?: string; duration_ms?: number | null })[] = useMemo(() => {
    if (full) return full;
    return release.tracks
      .map((m) => ({ mb_recording_id: m.mb_recording_id, title: m.title, disc: m.disc, position: m.position, duration_ms: m.duration_ms }))
      .filter((o, i, all) => all.findIndex((x) => trackKey(x) === trackKey(o)) === i)
      .sort((a, b) => a.disc - b.disc || a.position - b.position);
  }, [full, release.tracks]);
  const manyDiscs = new Set(options.map((o) => o.disc)).size > 1;
  const label = (o: { disc: number; position: number; number?: string }) =>
    `${manyDiscs ? `${o.disc}-` : ""}${o.number || String(o.position).padStart(2, "0")}`;
  const ordered = useMemo(
    () => songs.slice().sort((a, b) => (a.disc_number ?? 1) - (b.disc_number ?? 1) || (a.track_number ?? 999) - (b.track_number ?? 999) || a.title.localeCompare(b.title)),
    [songs],
  );
  const resolved = Object.fromEntries(ordered.map((s) => [s.id, resolvePick(picks[s.id], options)]));
  const used = new Map<string, number>();
  for (const o of Object.values(resolved)) if (o) used.set(trackKey(o), (used.get(trackKey(o)) ?? 0) + 1);
  const free = options.filter((o) => !used.has(trackKey(o)));
  const count = Object.values(resolved).filter(Boolean).length;
  const apply = useMutation({
    mutationFn: () => applyRelease({
      release: edition,
      fetch_cover: cover,
      use_genre: genre,
      tracks: ordered.flatMap((s) => {
        const o = resolved[s.id];
        // Without the edition's own track list the disc is the matched release's,
        // which another edition may split differently: the server then numbers it.
        return o ? [{ id: s.id, recording: o.mb_recording_id, disc: full || edition === release.mb_release_id ? o.disc : null }] : [];
      }),
    }),
    onSuccess: (s) => {
      toast.withAction(t("music.organize.mb.applied", { count: s.updated }), {
        label: t("music.organize.undo"),
        onClick: () => void undoBatch(s.batch_id).then(onApplied),
      });
      onApplied();
    },
    onError: (e) => toast.error(errorText(e, t("music.organize.mb.failed"))),
  });
  return (
    <div className="space-y-2 rounded-card border border-border p-2">
      {editions.length > 1 && (
        <div className="space-y-1">
          <p className="text-xs font-medium">{t("music.organize.mb.releases", { count: editions.length })}</p>
          <p className="text-xs text-muted">{t("music.organize.mb.editionsHint")}</p>
          <ul className="space-y-1">
            {shownEditions.map((r) => (
              <li key={r.mb_release_id}>
                <button type="button" onClick={() => setEdition(r.mb_release_id)}
                  className={cn("flex w-full items-center gap-2 rounded-md border px-2 py-1 text-left text-xs hover:bg-bg-alt",
                    r.mb_release_id === edition ? "border-accent bg-bg-alt" : "border-transparent")}>
                  <CoverArchiveThumb release={r.mb_release_id} size={28} />
                  <span className="min-w-0 flex-1">
                    <span className="flex flex-wrap items-center gap-1">
                      <span className="font-medium">{r.title}</span>
                      {r.disambiguation && <span className="text-muted">({r.disambiguation})</span>}
                      {r.status && r.status !== "Official" && <Pill tone="warning">{r.status === "Bootleg" ? t("music.organize.mb.status.bootleg") : r.status.toLowerCase()}</Pill>}
                    </span>
                    <span className="block text-muted">
                      {[r.country, r.date, (r.formats ?? []).join(" + "), t("music.organize.mb.trackCount", { count: r.track_count })].filter(Boolean).join(" · ")}
                    </span>
                  </span>
                </button>
              </li>
            ))}
          </ul>
          {!allEditions && editions.length > 5 && (
            <button type="button" className="text-xs text-accent hover:underline" onClick={() => setAllEditions(true)}>{t("music.organize.mb.showAll", { count: editions.length })}</button>
          )}
        </div>
      )}
      <p className="flex items-center gap-2 text-xs text-muted">
        {tracklist.isLoading && <Loader2 className="h-3 w-3 animate-spin" />}
        {t("music.organize.mb.pairSummary", { paired: count, songs: songs.length, tracks: full ? full.length : release.track_count })}
      </p>
      <ul className="divide-y divide-border">
        {ordered.map((s) => {
          const o = resolved[s.id];
          const songMs = (s.duration_secs ?? 0) * 1000;
          const diff = o?.duration_ms && songMs ? o.duration_ms - songMs : 0;
          const twice = !!o && (used.get(trackKey(o)) ?? 0) > 1;
          return (
            <li key={s.id} className="space-y-0.5 py-1.5 text-xs">
              <div className="flex items-baseline gap-2" title={s.path}>
                <span className="w-7 shrink-0 tabular-nums text-muted">{s.track_number ?? "–"}</span>
                <span className="min-w-0 flex-1 truncate font-medium">{s.title}</span>
                <span className="shrink-0 tabular-nums text-muted">{clock(s.duration_secs)}</span>
              </div>
              <select
                className={cn("w-full rounded border bg-card px-1 py-1", o ? "border-border" : "border-dashed border-border text-muted", (twice || Math.abs(diff) > 5000) && "border-warning")}
                value={o ? trackKey(o) : ""}
                aria-label={s.title}
                onChange={(e) => {
                  const next = options.find((x) => trackKey(x) === e.target.value);
                  setPicks((p) => ({ ...p, [s.id]: next ? { mb_recording_id: next.mb_recording_id, title: next.title, disc: next.disc, position: next.position } : null }));
                }}
              >
                <option value="">{t("music.organize.mb.skip")}</option>
                {options.map((x) => (
                  <option key={trackKey(x)} value={trackKey(x)}>
                    {`${label(x)}  ${x.title}${x.duration_ms ? `  (${clock(x.duration_ms / 1000)})` : ""}${used.has(trackKey(x)) && trackKey(x) !== (o && trackKey(o)) ? "  ✓" : ""}`}
                  </option>
                ))}
              </select>
              {o && normTitle(o.title) !== normTitle(s.title) && (
                <span className="block truncate"><span className="text-muted line-through">{s.title}</span> → <span className="text-success-text">{o.title}</span></span>
              )}
              {Math.abs(diff) > 5000 && (
                <span className="block text-warning">{t("music.organize.mb.lengthDiff", { diff: clock(Math.abs(diff) / 1000), longer: diff > 0 ? "yes" : "no" })}</span>
              )}
              {twice && <span className="block text-warning">{t("music.organize.mb.sameTrack")}</span>}
            </li>
          );
        })}
      </ul>
      {full && free.length > 0 && (
        <p className="text-xs text-muted">
          {t("music.organize.mb.freeTracks", { list: free.slice(0, 12).map((o) => `${label(o)} ${o.title}`).join(", ") + (free.length > 12 ? ", …" : "") })}
        </p>
      )}
      <label className="flex items-center gap-2 text-xs"><input type="checkbox" checked={cover} onChange={(e) => setCover(e.target.checked)} />{t("music.organize.mb.fetchCover")}</label>
      <label className="flex items-center gap-2 text-xs"><input type="checkbox" checked={genre} onChange={(e) => setGenre(e.target.checked)} />{t("music.organize.mb.useGenre")}</label>
      <Button size="sm" icon={<Check className="h-4 w-4" />} loading={apply.isPending} disabled={count === 0} onClick={() => apply.mutate()}>
        {t("music.organize.mb.applyRelease", { count })}
      </Button>
    </div>
  );
}

// ── An artist ───────────────────────────────────────────────────────────────

/** The album artist the list shows: rename it, set who it is on MusicBrainz,
 *  or merge it into another spelling of the same artist. */
function ArtistCard({ name, onChanged }: { name: string; onChanged: (name: string) => void }) {
  const { t } = useT();
  const found = useQuery({ queryKey: ["organize-contributor", name], queryFn: () => findContributors(name) });
  const who = (found.data ?? []).find((c) => c.name === name) ?? null;
  if (found.isLoading) return <Loader2 className="h-4 w-4 animate-spin" />;
  if (!who) return <p className="text-muted">{t("music.organize.artist.notFound")}</p>;
  return <ArtistForm key={who.id} who={who} onChanged={onChanged} />;
}

function ArtistForm({ who, onChanged }: { who: Contributor; onChanged: (name: string) => void }) {
  const { t } = useT();
  const qc = useQueryClient();
  const [name, setName] = useState(who.name);
  const [sortName, setSortName] = useState(who.sort_name ?? "");
  const [mb, setMb] = useState(who.musicbrainz_artist_id ?? "");
  const [other, setOther] = useState("");
  const others = useQuery({
    queryKey: ["organize-contributors", other],
    queryFn: () => findContributors(other),
    enabled: other.trim().length > 1,
  });
  const save = useMutation({
    mutationFn: () => updateContributor(who.id, {
      name: name.trim() !== who.name ? name.trim() : undefined,
      sort_name: sortName.trim() || null,
      musicbrainz_artist: mb.trim() || null,
    }),
    onSuccess: (c) => {
      toast.success(t("music.organize.artist.saved"));
      qc.invalidateQueries({ queryKey: ["organize-contributor"] });
      onChanged(c.name);
    },
    onError: (e) => toast.error(errorText(e, t("music.organize.saveFailed"))),
  });
  const merge = useMutation({
    mutationFn: (into: Contributor) => mergeContributor(who.id, into.id),
    onSuccess: (c) => {
      toast.success(t("music.organize.artist.merged", { name: c.name }));
      qc.invalidateQueries({ queryKey: ["organize-contributor"] });
      onChanged(c.name);
    },
    onError: (e) => toast.error(errorText(e, t("music.organize.artist.mergeFailed"))),
  });
  return (
    <div className="space-y-3">
      <form className="space-y-2" onSubmit={(e) => { e.preventDefault(); save.mutate(); }}>
        <Input label={t("music.organize.artist.name")} className="h-9" value={name} onChange={(e) => setName(e.target.value)} />
        <Input label={t("music.organize.artist.sortName")} className="h-9" value={sortName} onChange={(e) => setSortName(e.target.value)} placeholder={t("music.organize.artist.sortHint")} />
        <Input label={t("music.organize.artist.musicbrainz")} className="h-9" value={mb} onChange={(e) => setMb(e.target.value)} placeholder="musicbrainz.org/artist/…" />
        {who.musicbrainz_artist_id && (
          <a className="block text-xs text-accent-text underline" href={`https://musicbrainz.org/artist/${who.musicbrainz_artist_id}`} target="_blank" rel="noreferrer">
            {t("music.organize.artist.open")}
          </a>
        )}
        <Button type="submit" size="sm" icon={<Check className="h-4 w-4" />} loading={save.isPending} disabled={!name.trim()}>
          {t("music.organize.artist.save")}
        </Button>
      </form>
      <div className="space-y-2 border-t border-border pt-3">
        <p className="text-xs text-muted">{t("music.organize.artist.mergeHint")}</p>
        <Input className="h-9" value={other} onChange={(e) => setOther(e.target.value)} placeholder={t("music.organize.artist.mergeFind")} aria-label={t("music.organize.artist.mergeFind")} />
        <ul className="space-y-1">
          {(others.data ?? []).filter((c) => c.id !== who.id).map((c) => (
            <li key={c.id} className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate">{c.name}</span>
              <Button size="sm" variant="secondary" loading={merge.isPending && merge.variables?.id === c.id}
                onClick={() => { if (window.confirm(t("music.organize.artist.mergeConfirm", { from: who.name, into: c.name }))) merge.mutate(c); }}>
                {t("music.organize.artist.mergeInto")}
              </Button>
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}

// ── History ─────────────────────────────────────────────────────────────────

function HistoryView({ onChanged }: { onChanged: () => void }) {
  const { t } = useT();
  const tx = loose(t);
  const qc = useQueryClient();
  const [open, setOpen] = useState<string | null>(null);
  const batches = useInfiniteQuery({
    queryKey: ["organize-batches"],
    queryFn: ({ pageParam }) => listBatches(pageParam),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? null,
  });
  const undo = useMutation({
    mutationFn: (id: string) => undoBatch(id),
    onSuccess: (r) => {
      toast.success(t("music.organize.undone", { count: r.items }));
      qc.invalidateQueries({ queryKey: ["organize-batches"] });
      qc.invalidateQueries({ queryKey: ["organize-edits"] });
      onChanged();
    },
    onError: (e) => toast.error(errorText(e, t("music.organize.undoFailed"))),
  });
  const items = (batches.data?.pages ?? []).flatMap((p) => p.items);
  if (batches.isLoading) return <div className="p-4"><Skeleton className="h-64" /></div>;
  if (items.length === 0) return <p className="p-8 text-center text-sm text-muted">{t("music.organize.historyEmpty")}</p>;
  return (
    <div className="scroll-subtle min-h-0 flex-1 overflow-y-auto">
      <ul className="mx-auto max-w-3xl divide-y divide-border p-4">
        {items.map((b) => (
          <li key={b.batch_id} className="py-2">
            <div className="flex items-center gap-3">
              <History className="h-4 w-4 shrink-0 text-muted" />
              <button type="button" className="min-w-0 flex-1 text-left" onClick={() => setOpen(open === b.batch_id ? null : b.batch_id)}>
                <span className={cn("block truncate text-sm", b.undone && "text-muted line-through")}>{batchTitle(tx, b)}</span>
                <span className="block text-xs text-muted">{new Date(b.at).toLocaleString(intlLocale())} · {tx(`music.organize.source.${camel(b.source)}`)}</span>
              </button>
              {!b.undone && (
                <Button size="sm" variant="ghost" icon={<Undo2 className="h-4 w-4" />} loading={undo.isPending && undo.variables === b.batch_id} onClick={() => undo.mutate(b.batch_id)}>
                  {t("music.organize.undo")}
                </Button>
              )}
            </div>
            {open === b.batch_id && <BatchEdits batchId={b.batch_id} />}
          </li>
        ))}
      </ul>
      {batches.hasNextPage && (
        <div className="pb-6 text-center">
          <Button size="sm" variant="secondary" loading={batches.isFetchingNextPage} onClick={() => batches.fetchNextPage()}>{t("music.organize.more")}</Button>
        </div>
      )}
    </div>
  );
}

function batchTitle(t: Loose, b: EditBatch): string {
  const name = b.first_label ?? "";
  return b.items > 1 ? t("music.organize.batchMany", { name, count: b.items - 1 }) : name;
}

function BatchEdits({ batchId }: { batchId: string }) {
  const { t } = useT();
  const tx = loose(t);
  const edits = useQuery({ queryKey: ["organize-edits", batchId], queryFn: () => listEdits({ batch_id: batchId }) });
  if (edits.isLoading) return <Loader2 className="ml-7 mt-2 h-4 w-4 animate-spin" />;
  return (
    <ul className="ml-7 mt-2 space-y-2">
      {(edits.data ?? []).map((e) => (
        <li key={e.id} className="text-xs">
          <span className="font-medium">{e.item_label ?? e.item_id}</span>
          <table className="mt-1">
            <tbody>
              {Object.keys(e.after).map((k) => (
                <Row key={k} label={tx(`music.organize.field.${camel(k)}`)}>
                  <span className="text-muted line-through">{show(e.before[k])}</span> → <span>{show(e.after[k])}</span>
                </Row>
              ))}
            </tbody>
          </table>
        </li>
      ))}
    </ul>
  );
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <tr>
      <td className="pr-3 align-top text-muted">{label}</td>
      <td>{children}</td>
    </tr>
  );
}

function show(v: unknown): string {
  return v == null || v === "" ? "—" : String(v);
}
