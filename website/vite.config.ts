import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import { readFileSync } from 'node:fs'

const LOCALES = ['en', 'ar', 'de', 'es', 'fr', 'hi', 'ja', 'pt', 'ru', 'tr', 'zh']
const locale = process.env.LOCALE || 'en'
if (!LOCALES.includes(locale)) {
  throw new Error(`Unknown LOCALE "${locale}". Valid locale codes: ${LOCALES.join(', ')}`)
}

const metadata = JSON.parse(readFileSync('./i18n/meta.json', 'utf-8'))
const meta = metadata[locale] ?? metadata.en
const SITE_URL = 'https://legendary-brilliantforous.github.io/flashpilot'
const localeUrl = `${SITE_URL}/${locale}/`
const dir = locale === 'ar' ? 'rtl' : 'ltr'

// The site is published as static output. `base: './'` keeps every asset
// reference relative, so the same build works under a GitHub Pages project
// path, a custom domain, or a plain file server without a rebuild.
export default defineConfig({
  base: './',
  plugins: [
    react(),
    {
      name: 'locale-html',
      transformIndexHtml(html) {
        return html
          .replace(/<html lang="[^"]*"(\s+dir="[^"]*")?/, `<html lang="${locale}" dir="${dir}"`)
          .replace(/<title>[^<]*<\/title>/, `<title>${meta.title}</title>`)
          .replace(
            /<meta\s+name="description"\s+content="[^"]*"\s*\/>/,
            `<meta name="description" content="${meta.description}" />`,
          )
          .replace(
            /<link rel="canonical" href="[^"]*" \/>/,
            `<link rel="canonical" href="${localeUrl}" />`,
          )
          .replace(
            /<meta property="og:url" content="[^"]*" \/>/,
            `<meta property="og:url" content="${localeUrl}" />`,
          )
          .replace(
            /<meta property="og:title" content="[^"]*" \/>/,
            `<meta property="og:title" content="${meta.title}" />`,
          )
          .replace(
            /<meta\s+property="og:description"\s+content="[^"]*"\s*\/>/,
            `<meta property="og:description" content="${meta.ogDescription}" />`,
          )
          .replace(
            '</head>',
            [
              ...LOCALES.map(
                (code) =>
                  `    <link rel="alternate" hreflang="${code}" href="${SITE_URL}/${code}/" />`,
              ),
              `    <link rel="alternate" hreflang="x-default" href="${SITE_URL}/en/" />`,
              '  </head>',
            ].join('\n'),
          )
      },
    },
  ],
  define: {
    __LOCALE__: JSON.stringify(locale),
  },
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    sourcemap: false,
    chunkSizeWarningLimit: 900,
  },
})
