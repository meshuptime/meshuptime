// Imported first in main.tsx so the theme is set before React renders. index.html carries no
// inline script because the production CSP forbids them.
import { applyStoredTheme } from './theme'

applyStoredTheme()
