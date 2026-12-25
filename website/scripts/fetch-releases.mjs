import {
  mkdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const API_URL =
  'https://api.github.com/repos/Legendary-Brilliantforous/flashpilot/releases?per_page=20'
const OUTPUT = fileURLToPath(
  new URL('../src/data/releases.generated.json', import.meta.url),
)
const TEMP_OUTPUT = `${OUTPUT}.${process.pid}.tmp`
const SUMMARY_LIMIT = 140
const RELEASE_PREFIX =
  /^FlashPilot\s+v?\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?\s*(?:(?::|[-–—])\s*)?/i

function stripMarkdown(value) {
  return String(value ?? '')
    .replace(/<!--[\s\S]*?-->/g, ' ')
    .replace(/```(?:[^\n]*)?\n?/g, ' ')
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/\[([^\]]+)\]\[[^\]]*\]/g, '$1')
    .replace(/^\s*\[[^\]]+\]:\s+\S+.*$/gm, ' ')
    .replace(/<[^>]+>/g, ' ')
    .replace(/^\s{0,3}(?:#{1,6}\s+|>\s?|[-+*]\s+|\d+[.)]\s+)/gm, '')
    .replace(/(\*\*|__)(.*?)\1/g, '$2')
    .replace(/(\*|_)(.*?)\1/g, '$2')
    .replace(/~~(.*?)~~/g, '$1')
    .replace(/`([^`]*)`/g, '$1')
    .replace(/[*`~]/g, '')
    .replace(/\\([\\`*_{}\[\]()#+\-.!])/g, '$1')
    .replace(/\s+/g, ' ')
    .trim()
}

function firstParagraph(value) {
  return String(value ?? '').trim().split(/\r?\n\s*\r?\n/, 1)[0]
}

function summarise(...candidates) {
  for (const candidate of candidates) {
    const text = stripMarkdown(candidate).replace(RELEASE_PREFIX, '').trim()
    if (!text) continue
    if (text.length <= SUMMARY_LIMIT) return text

    const excerpt = text.slice(0, SUMMARY_LIMIT - 1)
    const lastSpace = excerpt.lastIndexOf(' ')
    const end = lastSpace > 0 ? lastSpace : excerpt.length
    return `${excerpt.slice(0, end).trimEnd()}…`
  }
  return ''
}

function mapRelease(release) {
  if (!release || typeof release !== 'object') return null

  const assets = Array.isArray(release.assets) ? release.assets : []
  const asset = assets.find(
    (candidate) =>
      typeof candidate?.name === 'string' &&
      candidate.name.toLowerCase().endsWith('.deb') &&
      Number.isFinite(candidate.size) &&
      candidate.size >= 0,
  )

  if (
    !asset ||
    typeof release.tag_name !== 'string' ||
    !release.tag_name.trim() ||
    typeof release.published_at !== 'string'
  ) {
    return null
  }

  const date = release.published_at.slice(0, 10)
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) return null

  return {
    version: release.tag_name,
    date,
    notes:
      summarise(firstParagraph(release.body), release.name) || release.tag_name,
    asset: asset.name,
    size: `${(asset.size / (1024 * 1024)).toFixed(1)} MB`,
  }
}

async function main() {
  const headers = {
    Accept: 'application/vnd.github+json',
    'User-Agent': 'flashpilot-site-build',
    'X-GitHub-Api-Version': '2022-11-28',
  }
  if (process.env.GITHUB_TOKEN) {
    headers.Authorization = `Bearer ${process.env.GITHUB_TOKEN}`
  }

  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), 10_000)
  let response
  try {
    response = await fetch(API_URL, { headers, signal: controller.signal })
  } finally {
    clearTimeout(timeout)
  }

  if (!response.ok) {
    throw new Error(`GitHub API returned HTTP ${response.status}`)
  }

  const payload = await response.json()
  if (!Array.isArray(payload)) {
    throw new Error('GitHub API returned an unexpected response')
  }

  const releases = payload.map(mapRelease).filter(Boolean)
  if (releases.length === 0) {
    throw new Error('No releases with valid .deb assets were found')
  }

  mkdirSync(dirname(OUTPUT), { recursive: true })
  writeFileSync(TEMP_OUTPUT, `${JSON.stringify(releases, null, 2)}\n`, 'utf8')
  renameSync(TEMP_OUTPUT, OUTPUT)
  console.log(`[fetch-releases] Wrote ${releases.length} releases to ${OUTPUT}`)
}

try {
  await main()
} catch (error) {
  try {
    rmSync(TEMP_OUTPUT, { force: true })
  } catch {
    // The original error is more useful to the build log than temp cleanup.
  }
  const message = error instanceof Error ? error.message : String(error)
  console.warn(
    `[fetch-releases] Warning: ${message}. Keeping existing generated data and the bundled fallback.`,
  )
  process.exitCode = 0
}
