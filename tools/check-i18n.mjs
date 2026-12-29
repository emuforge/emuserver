#!/usr/bin/env node
/*
 * Validates that every locale in web/translations.js has 100% key parity with `en`,
 * matching `{placeholder}` variables, non-empty strings, and no em dashes.
 */
import { translations } from "../web/translations.js";

const EXPECTED_LOCALES = [
  "en", "es", "pt", "fr", "de", "it", "nl", "pl",
  "ru", "tr", "vi", "da", "ja", "zh-CN", "zh-TW", "ko",
];

function flatten(obj, prefix = "") {
  const out = new Map();
  for (const [k, v] of Object.entries(obj)) {
    const key = prefix ? `${prefix}.${k}` : k;
    if (v && typeof v === "object" && !Array.isArray(v)) {
      for (const [ck, cv] of flatten(v, key)) out.set(ck, cv);
    } else if (typeof v === "string") {
      out.set(key, v);
    }
  }
  return out;
}

function placeholders(str) {
  return [...str.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort().join(",");
}

let errors = 0;
const actualLocales = Object.keys(translations);
for (const loc of EXPECTED_LOCALES) {
  if (!actualLocales.includes(loc)) {
    console.error(`Missing locale: ${loc}`);
    errors++;
  }
}

const en = flatten(translations.en);
for (const loc of EXPECTED_LOCALES) {
  if (!translations[loc]) continue;
  const flat = flatten(translations[loc]);
  for (const [k, enVal] of en) {
    if (!flat.has(k)) {
      console.error(`[${loc}] missing key: ${k}`);
      errors++;
      continue;
    }
    const val = flat.get(k);
    if (!val.trim() && enVal.trim()) {
      console.error(`[${loc}] empty translation for key: ${k}`);
      errors++;
    }
    if (val.includes("\u2014")) {
      console.error(`[${loc}] em dash found in key: ${k}`);
      errors++;
    }
    if (placeholders(val) !== placeholders(enVal)) {
      console.error(`[${loc}] placeholder mismatch in ${k}: expected {${placeholders(enVal)}}, got {${placeholders(val)}}`);
      errors++;
    }
  }
  for (const k of flat.keys()) {
    if (!en.has(k)) {
      console.error(`[${loc}] extra key not in en: ${k}`);
      errors++;
    }
  }
}

if (errors > 0) {
  process.exit(1);
}
console.log(`emuserver web i18n OK: ${EXPECTED_LOCALES.length} locales x ${en.size} keys verified.`);
