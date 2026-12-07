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

class Theme {
  pref = $state<ThemePref>(stored());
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

  private apply() {
    this.resolved = this.pref === "system" ? (media?.matches ? "dark" : "light") : this.pref;
    document.documentElement.dataset.theme = this.resolved;
  }
}

export const theme = new Theme();
