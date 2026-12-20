/**
 * Two languages: English at the site root (collection `docs`) and Vietnamese
 * under /vi/ (collection `vi`). A Vietnamese page has the same path as its
 * English original, so each page maps to the other by adding or removing the
 * /vi prefix.
 */
import { getCollection } from "astro:content";
import type { Breadcrumb, SidebarItem } from "@cloudflare/nimbus-docs/types";

export type Lang = "en" | "vi";

export const LANGS: ReadonlyArray<{ lang: Lang; label: string; short: string }> = [
  { lang: "en", label: "English", short: "EN" },
  { lang: "vi", label: "Tiếng Việt", short: "VI" },
];

const VI_PREFIX = "/vi";

const UI = {
  en: {
    onThisPage: "On this page",
    tableOfContents: "Table of contents",
    jumpToSection: "Jump to section",
    overview: "Overview",
    updated: "Updated",
    copyPage: "Copy page",
    viewAsMarkdown: "View as Markdown",
    previous: "Previous",
    next: "Next",
    search: "Search",
    searchDocs: "Search documentation",
    searchPlaceholder: "Search documentation…",
    filterPlaceholder: "Filter…",
    editPage: "Edit this page",
    language: "Language",
    home: "Home",
  },
  vi: {
    onThisPage: "Trên trang này",
    tableOfContents: "Mục lục",
    jumpToSection: "Đến mục",
    overview: "Tổng quan",
    updated: "Cập nhật",
    copyPage: "Sao chép trang",
    viewAsMarkdown: "Xem dạng Markdown",
    previous: "Trang trước",
    next: "Trang sau",
    search: "Tìm kiếm",
    searchDocs: "Tìm trong tài liệu",
    searchPlaceholder: "Tìm trong tài liệu…",
    filterPlaceholder: "Lọc…",
    editPage: "Sửa trang này",
    language: "Ngôn ngữ",
    home: "Trang chủ",
  },
} as const;

export type UiKey = keyof (typeof UI)["en"];

/** The language of a URL path (base already stripped). */
export function langOf(pathname: string): Lang {
  return pathname === VI_PREFIX || pathname.startsWith(`${VI_PREFIX}/`) ? "vi" : "en";
}

/** UI string lookup for a URL path. */
export function uiFor(pathname: string): (key: UiKey) => string {
  const strings = UI[langOf(pathname)];
  return (key) => strings[key];
}

/** The English path of any page path: `/vi/guides/x/` -> `/guides/x/`. */
export function toEnglishPath(pathname: string): string {
  if (langOf(pathname) === "en") return pathname;
  const rest = pathname.slice(VI_PREFIX.length);
  return rest === "" ? "/" : rest;
}

/** The same page in another language. */
export function switchLangPath(pathname: string, to: Lang): string {
  const english = toEnglishPath(pathname);
  if (to === "en") return english;
  return english === "/" ? `${VI_PREFIX}/` : `${VI_PREFIX}${english}`;
}

/** Internal links only: `/x/` -> `/vi/x/`; external and anchors pass through. */
function localizeHref(href: string): string {
  return href.startsWith("/") && !href.startsWith("//") ? switchLangPath(href, "vi") : href;
}

type ViEntry = { title: string; sidebarLabel?: string; groupLabel?: string };

/**
 * Vietnamese titles keyed by English path (`/`, `/concepts/`,
 * `/concepts/determinism/`).
 */
async function viEntriesByEnglishPath(): Promise<Map<string, ViEntry>> {
  const entries = await getCollection("vi");
  return new Map(
    entries.map((entry) => {
      const id = entry.id.replace(/(^|\/)index$/, "");
      const path = id === "" ? "/" : `/${id}/`;
      const sidebar = entry.data.sidebar as
        | { label?: string; group?: { label?: string } }
        | undefined;
      return [
        path,
        { title: entry.data.title, sidebarLabel: sidebar?.label, groupLabel: sidebar?.group?.label },
      ];
    }),
  );
}

const withSlash = (href: string): string => (href.endsWith("/") ? href : `${href}/`);

/**
 * Turns the English sidebar into the Vietnamese one: hrefs gain /vi, labels
 * come from the Vietnamese pages' frontmatter. Built from the English tree so
 * order, grouping and the current-page mark stay identical in both languages.
 */
export async function localizeSidebar(tree: SidebarItem[]): Promise<SidebarItem[]> {
  const vi = await viEntriesByEnglishPath();
  const overview = UI.vi.overview;

  const walk = (items: SidebarItem[]): SidebarItem[] =>
    items.map((item): SidebarItem => {
      if (item.type === "group") {
        // A group is labelled by its landing page (`indexHref`).
        const landing = item.indexHref ? vi.get(withSlash(item.indexHref)) : undefined;
        return {
          ...item,
          label: landing?.groupLabel ?? landing?.title ?? item.label,
          indexHref: item.indexHref ? localizeHref(item.indexHref) : item.indexHref,
          children: walk(item.children),
        };
      }
      if (item.type === "link") {
        const entry = vi.get(withSlash(item.href));
        const label =
          item.label === UI.en.overview ? overview : (entry?.sidebarLabel ?? entry?.title ?? item.label);
        return { ...item, label, href: localizeHref(item.href) };
      }
      return item;
    });

  return walk(tree);
}

/** Breadcrumbs for a Vietnamese page, from the English trail. */
export async function localizeBreadcrumbs(crumbs: Breadcrumb[]): Promise<Breadcrumb[]> {
  const vi = await viEntriesByEnglishPath();
  return crumbs.map((crumb) => {
    const href = crumb.href ? withSlash(crumb.href) : undefined;
    const entry = href ? vi.get(href) : undefined;
    const label =
      href === "/" ? UI.vi.home : (entry?.groupLabel ?? entry?.sidebarLabel ?? entry?.title ?? crumb.label);
    return { ...crumb, label, href: crumb.href ? localizeHref(crumb.href) : crumb.href };
  });
}
