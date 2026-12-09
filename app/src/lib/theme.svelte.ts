// Light / dark / follow-the-system appearance. Kept in localStorage (it is a
// display preference, not library data) so it applies before the library opens.
export type ThemePref = "system" | "light" | "dark";

const KEY = "dictate.theme";
const media = typeof matchMedia === "function" ? matchMedia("(prefers-color-scheme: dark)") : null;

function stored(): ThemePref {
  try {
    const v = localStorage.getItem(KEY);
    return v === "light" || v === "dark" ? v : "system";
  } catch {
    return "system";
  }
}

export type TextSize = "small" | "medium" | "large";
const SIZE_KEY = "dictate.textSize";
const ZOOM: Record<TextSize, string> = { small: "0.9", medium: "1", large: "1.15" };

function storedSize(): TextSize {
  try {
    const v = localStorage.getItem(SIZE_KEY);
    return v === "small" || v === "large" ? v : "medium";
  } catch {
    return "medium";
  }
}

class Theme {
  pref = $state<ThemePref>(stored());
  size = $state<TextSize>(storedSize());
  resolved = $state<"light" | "dark">("light");

  constructor() {
    this.apply();
    media?.addEventListener("change", () => this.apply());
  }

  set(p: ThemePref) {
    this.pref = p;
    try {
      if (p === "system") localStorage.removeItem(KEY);
      else localStorage.setItem(KEY, p);
    } catch {
      /* private mode: the choice lasts until the window closes */
    }
    this.apply();
  }

  setSize(s: TextSize) {
    this.size = s;
    try {
      localStorage.setItem(SIZE_KEY, s);
    } catch {
      /* lasts until the window closes */
    }
    this.apply();
  }

  private apply() {
    document.documentElement.style.setProperty("zoom", ZOOM[this.size]);
    this.resolved = this.pref === "system" ? (media?.matches ? "dark" : "light") : this.pref;
    document.documentElement.dataset.theme = this.resolved;
  }
}

export const theme = new Theme();
