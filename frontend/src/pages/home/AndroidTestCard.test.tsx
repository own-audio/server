// SPDX-License-Identifier: AGPL-3.0-or-later
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";

const stored = new Map<string, string>();
const auth = vi.hoisted(() => ({ user: { id: "u1" } as { id: string } | null }));
vi.stubGlobal("localStorage", {
  getItem: (k: string) => stored.get(k) ?? null,
  setItem: (k: string, v: string) => void stored.set(k, v),
  removeItem: (k: string) => void stored.delete(k),
});
vi.mock("../../store/authStore", () => ({
  useAuthStore: Object.assign((pick: (s: typeof auth) => unknown) => pick(auth), { getState: () => auth }),
}));

const { useI18n } = await import("../../i18n");
const { AndroidTestCard } = await import("./AndroidTestCard");
const { TooltipProvider } = await import("../../components/ui");
useI18n.setState({ locale: "en" });

const url = "https://example.com/apps/#android";
const html = (to?: string) => renderToStaticMarkup(<TooltipProvider><AndroidTestCard url={to} /></TooltipProvider>);

describe("AndroidTestCard", () => {
  beforeEach(() => {
    stored.clear();
    auth.user = { id: "u1" };
  });

  it("links to the page the build names", () => {
    expect(html(url)).toContain(`href="${url}"`);
  });

  it("is not there in a build that names none, or before sign-in", () => {
    expect(html("")).toBe("");
    expect(html()).toBe("");
    auth.user = null;
    expect(html(url)).toBe("");
  });

  it("stays hidden for the account that hid it, not for another", () => {
    stored.set("own-audio-android-test-dismissed.u1", "1");
    expect(html(url)).toBe("");
    auth.user = { id: "u2" };
    expect(html(url)).toContain(url);
  });
});
