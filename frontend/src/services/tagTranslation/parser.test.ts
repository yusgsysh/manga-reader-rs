import { describe, expect, it } from "vitest";
import { getTagKey, parseDb } from "./parser";

const fixture = {
  version: 7,
  data: [
    {
      namespace: "rows",
      count: 13,
      data: {
        female: { name: "<p>女性</p>" },
        male: { name: "<p>男性</p>" },
      },
    },
    {
      namespace: "female",
      count: 612,
      data: {
        yuri: { name: "<p>百合</p>", intro: "<p>百合题材</p>" },
      },
    },
    {
      namespace: "artist",
      count: 15614,
      data: {
        "Foo Bar": { name: "<p>富棒</p>" },
      },
    },
  ],
};

describe("parseDb", () => {
  const index = parseDb(fixture);

  it("stores translations in columnar rows with map indices", () => {
    const yuri = index.translationMap.get("female:yuri");
    const artist = index.translationMap.get("artist:Foo Bar");
    // Namespace translations from the "rows" section occupy the first two rows.
    expect(yuri).toBe(2);
    expect(artist).toBe(3);
    expect(index.rows.translations[yuri!]).toBe("百合");
    expect(index.rows.descriptions[yuri!]).toBe("百合题材");
    expect(index.rows.translations[artist!]).toBe("富棒");
    expect(index.rows.searchKeys[yuri!]).toBe("百合\0yuri");
    expect(index.rows.tags).toHaveLength(index.translationMap.size);
    expect(index.rows.namespaces).toHaveLength(index.translationMap.size);
    expect(index.rows.descriptions).toHaveLength(index.translationMap.size);
    expect(index.rows.searchKeys).toHaveLength(index.translationMap.size);
  });

  it("keeps only the last value for duplicate upstream keys", () => {
    const duplicated = parseDb({
      data: [
        { namespace: "artist", data: { same: { name: "first" } } },
        { namespace: "artist", data: { same: { name: "last" } } },
      ],
    });
    expect(duplicated.translationMap.size).toBe(1);
    expect(duplicated.rows.translations).toEqual(["last"]);
  });

  it("builds the namespace map from rows data", () => {
    expect(index.namespaceMap.get("female")).toBe("女性");
    expect(index.namespaceMap.get("male")).toBe("男性");
  });

  it("records version", () => {
    expect(index.version).toBe("7");
  });
});

describe("getTagKey", () => {
  it("returns namespace:name", () => {
    expect(getTagKey({ namespace: "female", name: "yuri" })).toBe(
      "female:yuri",
    );
  });

  it("returns :name for empty namespace", () => {
    expect(getTagKey({ namespace: "", name: "full color" })).toBe(
      ":full color",
    );
  });
});
