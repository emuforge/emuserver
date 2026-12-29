/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

/**
 * Browser internationalization for emuserver's web chrome (login, modals, boot
 * progress, toasts) synchronized with the emuforge WASM frontend.
 *
 * Keying mirrors Selkies' `i18n.ts`: resolves BCP-47 tags from
 * `navigator.languages` / `navigator.language`, splits Chinese by script/region
 * (`zh-Hant`/`TW`/`HK`/`MO` -> `zh-TW`, else `zh-CN`), falls back to English
 * per missing key, and interpolates `{name}` placeholders.
 */
import { translations } from "./translations.js";

const SUPPORTED = Object.keys(translations);
let overrideLocale = null;
let activeLocale = "en";

/**
 * Resolves a single BCP-47 tag to a supported locale key, or `null` if unsupported.
 * @param {string} langCode
 * @returns {string | null}
 */
export function resolveLocale(langCode) {
  if (!langCode || typeof langCode !== "string") return null;
  const cleaned = langCode.trim().split(/[.@]/)[0].trim();
  if (!cleaned) return null;
  const parts = cleaned.toLowerCase().split(/[-_]/).filter(Boolean);
  if (!parts.length) return null;
  if (parts[0] === "zh") {
    const isTrad = parts.slice(1).some((p) => ["hant", "tw", "hk", "mo"].includes(p));
    return isTrad ? "zh-TW" : "zh-CN";
  }
  return Object.prototype.hasOwnProperty.call(translations, parts[0]) ? parts[0] : null;
}

/**
 * Returns the browser's preferred BCP-47 language list as a comma-separated string
 * suitable for forwarding into the WASM frontend (`ef_set_locale`).
 * @returns {string}
 */
export function browserLocaleHint() {
  if (typeof navigator === "undefined") return "en";
  const list = Array.isArray(navigator.languages) && navigator.languages.length
    ? navigator.languages
    : (navigator.language ? [navigator.language] : []);
  const clean = list.map((s) => String(s || "").trim()).filter(Boolean);
  return clean.length ? clean.join(",") : "en";
}

/**
 * Resolves the best supported locale from the browser's preference list.
 * @returns {string}
 */
export function detectBrowserLocale() {
  const tags = browserLocaleHint().split(",").map((s) => s.trim()).filter(Boolean);
  for (const tag of tags) {
    const hit = resolveLocale(tag);
    if (hit) return hit;
  }
  return "en";
}

function refreshActiveLocale() {
  activeLocale = (overrideLocale && translations[overrideLocale])
    ? overrideLocale
    : detectBrowserLocale();
  if (typeof document !== "undefined" && document.documentElement) {
    document.documentElement.lang = activeLocale;
  }
  return activeLocale;
}

refreshActiveLocale();

/** @returns {string} Active locale code (`en`, `es`, `zh-CN`, ...). */
export function currentLocale() {
  return activeLocale;
}

/**
 * Applies an explicit user language override from `settings.txt` (or `null` / `"auto"`
 * to follow browser preferences) and updates `<html lang>` + static DOM labels.
 * @param {string | null | undefined} code
 */
export function setLanguageOverride(code) {
  const trimmed = typeof code === "string" ? code.trim() : "";
  overrideLocale = (!trimmed || trimmed.toLowerCase() === "auto") ? null : resolveLocale(trimmed);
  refreshActiveLocale();
  applyDom();
}

/**
 * Extracts `language = ...` from `settings.txt` text and applies it as override.
 * @param {string} settingsText
 */
export function syncLocaleFromSettingsText(settingsText) {
  if (typeof settingsText !== "string") return;
  let found = null;
  for (const line of settingsText.split(/\r?\n/)) {
    const idx = line.indexOf("=");
    if (idx === -1) continue;
    const key = line.slice(0, idx).trim();
    if (key === "language") {
      found = line.slice(idx + 1).trim();
    }
  }
  setLanguageOverride(found);
}

function lookup(table, key) {
  let node = table;
  for (const part of key.split(".")) {
    if (!node || typeof node !== "object" || !Object.prototype.hasOwnProperty.call(node, part)) {
      return undefined;
    }
    node = node[part];
  }
  return typeof node === "string" ? node : undefined;
}

function interpolate(text, vars) {
  if (!vars) return text;
  return text.replace(/\{(\w+)\}/g, (match, name) => (
    vars[name] !== undefined ? String(vars[name]) : match
  ));
}

/**
 * Translates a dotted key in the active locale, falling back to English and then `key`.
 * @param {string} key
 * @param {Record<string, unknown>} [vars]
 * @returns {string}
 */
export function t(key, vars) {
  const dict = translations[activeLocale] || translations.en;
  const hit = lookup(dict, key) ?? lookup(translations.en, key);
  if (hit !== undefined) return interpolate(hit, vars);
  return key;
}

/**
 * Translates all elements marked with `data-i18n` or `data-i18n-placeholder` inside `root`.
 * @param {ParentNode} [root]
 */
export function applyDom(root = typeof document !== "undefined" ? document : null) {
  if (!root) return;
  for (const el of root.querySelectorAll("[data-i18n]")) {
    const key = el.getAttribute("data-i18n");
    if (key) el.textContent = t(key);
  }
  for (const el of root.querySelectorAll("[data-i18n-placeholder]")) {
    const key = el.getAttribute("data-i18n-placeholder");
    if (key) el.setAttribute("placeholder", t(key));
  }
}

/** List of all supported locale codes. */
export const supportedLocales = SUPPORTED;
