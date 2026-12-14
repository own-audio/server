// SPDX-License-Identifier: AGPL-3.0-or-later
import { describe, expect, it } from "vitest";
import { groupState, withGroup } from "./groupAccess";
import type { MemberAccess } from "../../api/family";

const access = (policy: string, grants: [string, string][] = []): MemberAccess => ({
  user_id: "u",
  policies: [{ media_kind: "music", policy }],
  grants: grants.map(([item_id, effect]) => ({ media_kind: "music", item_id, effect })),
});

describe("groupState", () => {
  it("follows the default when there are no exceptions", () => {
    expect(groupState(access("allow_all"), "music", ["a", "b"])).toBe("all");
    expect(groupState(access("deny_all"), "music", ["a", "b"])).toBe("none");
  });
  it("is some when exceptions split the group", () => {
    expect(groupState(access("deny_all", [["a", "allow"]]), "music", ["a", "b"])).toBe("some");
  });
});

describe("withGroup", () => {
  it("allowing under deny_all adds exceptions and keeps others", () => {
    expect(withGroup(access("deny_all", [["x", "allow"]]), "music", ["a", "b"], true)).toEqual({ allow: ["x", "a", "b"], deny: [] });
  });
  it("allowing under allow_all drops denials instead of storing the default", () => {
    expect(withGroup(access("allow_all", [["a", "deny"], ["x", "deny"]]), "music", ["a", "b"], true)).toEqual({ allow: [], deny: ["x"] });
  });
  it("denying under allow_all stores denials", () => {
    expect(withGroup(access("allow_all"), "music", ["a"], false)).toEqual({ allow: [], deny: ["a"] });
  });
});
