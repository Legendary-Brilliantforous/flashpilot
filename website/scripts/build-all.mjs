import { execSync } from 'node:child_process'
import { mkdirSync, writeFileSync, cpSync, rmSync, existsSync } from 'node:fs'
import { join } from 'node:path'

const locales = ['en', 'ar', 'de', 'es', 'fr', 'hi', 'ja', 'pt', 'ru', 'tr', 'zh']
const dist = 'dist'
const SITE_URL = 'https://legendary-brilliantforous.github.io/flashpilot'
const localeUrl = (code) => `${SITE_URL}/${code}/`

console.log('=== fetch releases ===')
execSync('node scripts/fetch-releases.mjs', { stdio: 'inherit' })

console.log('=== typecheck ===')
execSync('npx tsc -b', { stdio: 'inherit' })

// Clean previous output.
if (existsSync(dist)) rmSync(dist, { recursive: true, force: true })
mkdirSync(dist, { recursive: true })

for (const code of locales) {
  console.log(`\n=== building locale: ${code} ===`)
  execSync(`LOCALE=${code} npx vite build --outDir dist/${code}`, {
    stdio: 'inherit',
    env: { ...process.env, LOCALE: code },
  })
}

// Root redirect to default locale.
const redirectPage = (base = '') =>
  `<!doctype html><html lang="en"><head><meta charset="UTF-8" />${base}<meta http-equiv="refresh" content="0; url=./en/" /><title>FlashPilot</title></head><body><a href="./en/">FlashPilot</a></body></html>`
writeFileSync(join(dist, 'index.html'), redirectPage())

// Pages serves 404.html at the missing URL. A root <base> keeps ./en/ correct
// at any nesting depth without hardcoding the project path in the redirect.
writeFileSync(join(dist, '404.html'), redirectPage(`<base href="${SITE_URL}/" />`))

// Generate the full reciprocal alternate cluster for every locale URL.
const alternates = [...locales, 'x-default']
  .map((code) => {
    const target = code === 'x-default' ? 'en' : code
    return `    <xhtml:link rel="alternate" hreflang="${code}" href="${localeUrl(target)}" />`
  })
  .join('\n')
const urls = locales
  .map((code) => `  <url>\n    <loc>${localeUrl(code)}</loc>\n${alternates}\n  </url>`)
  .join('\n')
const sitemap = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">\n${urls}\n</urlset>\n`
writeFileSync(join(dist, 'sitemap.xml'), sitemap)

// Replace the stale public/sitemap.xml copied into each locale build. The
// robots.txt Sitemap URL continues to point at this same document at the root.
for (const code of locales) {
  writeFileSync(join(dist, code, 'sitemap.xml'), sitemap)
}

// Copy robots.txt + favicon + img to root (from en build).
for (const f of ['robots.txt', 'favicon.svg']) {
  if (existsSync(join(dist, 'en', f))) cpSync(join(dist, 'en', f), join(dist, f))
}
if (existsSync(join(dist, 'en', 'img'))) cpSync(join(dist, 'en', 'img'), join(dist, 'img'), { recursive: true })

console.log('\n=== build:all complete ===')