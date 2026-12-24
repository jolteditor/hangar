/** Whether the page is light or dark. The system decides unless the person has. */
const KEY = 'hangar-appearance'

export const THEMES = { system: 'System', light: 'Light', dark: 'Dark' }
export type Theme = keyof typeof THEMES

export function theme(): Theme {
  const kept = localStorage.getItem(KEY)
  return kept === 'light' || kept === 'dark' ? kept : 'system'
}

export function setTheme(theme: Theme) {
  if (theme === 'system') localStorage.removeItem(KEY)
  else localStorage.setItem(KEY, theme)
  showTheme()
}

export function showTheme() {
  document.documentElement.dataset.theme = theme()
}
