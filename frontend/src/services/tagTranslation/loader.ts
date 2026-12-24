import { readCachedDb, writeCachedDb } from "./database";
import { nextIdle } from "../../lib/idle";

const LOCAL_DB_URL =
  import.meta.env.VITE_TAG_TRANSLATION_DB_URL || "/db.text.js";

const REMOTE_DB_URL =
  import.meta.env.VITE_TAG_TRANSLATION_REMOTE_URL ||
  "https://github.com/EhTagTranslation/Database/releases/latest/download/db.text.js";
const REMOTE_DB_INTEGRITY =
  import.meta.env.VITE_TAG_TRANSLATION_REMOTE_INTEGRITY || "";

const CALLBACK_NAME = "load_ehtagtranslation_db_text";
const SCRIPT_TIMEOUT_MS = 15_000;

interface GlobalWithCallback {
  [CALLBACK_NAME]?: (data: unknown) => void;
}

interface JsonpOptions {
  /** Optional SRI digest; pins the remote JSONP script when configured. */
  integrity?: string;
}

export function loadViaJsonp(
  url: string,
  options: JsonpOptions = {},
): Promise<unknown> {
  return new Promise((resolve, reject) => {
    let settled = false;
    const globalObj = window as unknown as GlobalWithCallback;

    const previousCallback = globalObj[CALLBACK_NAME];
    const callback = (data: unknown) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(data);
    };
    const script = document.createElement("script");
    const cleanup = () => {
      window.clearTimeout(timer);
      script.remove();
      // Do not clobber a newer load's callback if requests overlap.
      if (globalObj[CALLBACK_NAME] === callback) {
        if (previousCallback !== undefined) {
          globalObj[CALLBACK_NAME] = previousCallback;
        } else {
          delete globalObj[CALLBACK_NAME];
        }
      }
    };

    globalObj[CALLBACK_NAME] = callback;

    script.src = url;
    script.async = true;
    script.referrerPolicy = "no-referrer";
    if (options.integrity) {
      script.integrity = options.integrity;
      script.crossOrigin = "anonymous";
    }
    script.onerror = () => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error("Failed to load tag translation database script"));
    };
    // A stalled script otherwise leaves the pending promise cached forever and
    // prevents the page lifetime from retrying the translation database load.
    const timer = window.setTimeout(() => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error("Tag translation database script load timed out"));
    }, SCRIPT_TIMEOUT_MS);
    document.head.appendChild(script);
  });
}

export async function loadDb(): Promise<unknown> {
  // Reading IndexedDB (structured-clone of ~3 MB) and executing the inflate
  // script are both main-thread blocks; hold both back until the browser is
  // idle so they never land inside a route transition or a scroll.
  await nextIdle();
  const cached = await readCachedDb();
  if (cached !== undefined) return cached;
  return loadViaJsonp(LOCAL_DB_URL);
}

export async function updateDb(): Promise<unknown> {
  const data = await loadViaJsonp(REMOTE_DB_URL, {
    integrity: REMOTE_DB_INTEGRITY,
  });
  await writeCachedDb(data);
  return data;
}
