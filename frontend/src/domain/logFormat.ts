export type LogLevel = 'error' | 'warn' | 'info' | 'debug'

export type LogLevelToken = {
  level: LogLevel
  index: number
  length: number
  text: string
}

export type JsonSnippet = {
  raw: string
  formatted: string
}

export type LineFilterOptions = {
  include: string
  exclude: string
  regex: boolean
  caseInsensitive: boolean
}

const LOG_LEVEL_PATTERN = /\b(FATAL|ERROR|WARNING|WARN|INFO|DEBUG|TRACE)\b/i
const TRACE_ID_FIELD_PATTERN = /\btrace[_-]?id\b\s*["']?\s*[=:]\s*["']?([A-Za-z0-9_-]{8,64})/i
const TRACE_ID_HEX_PATTERN = /\b[a-f0-9]{32}\b/
const TRACE_ID_UUID_PATTERN = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/i

function escapeRegExp(value: string) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

function levelFromToken(token: string): LogLevel {
  const normalized = token.toUpperCase()
  if (normalized === 'FATAL' || normalized === 'ERROR') return 'error'
  if (normalized === 'WARNING' || normalized === 'WARN') return 'warn'
  if (normalized === 'INFO') return 'info'
  return 'debug'
}

export function findLogLevelToken(content: string): LogLevelToken | null {
  const match = LOG_LEVEL_PATTERN.exec(content)
  if (!match || match.index === undefined) return null

  return {
    level: levelFromToken(match[1]),
    index: match.index,
    length: match[0].length,
    text: match[0],
  }
}

export function detectLogLevel(content: string): LogLevel | null {
  return findLogLevelToken(content)?.level ?? null
}

export function extractTraceId(content: string): string | null {
  const field = TRACE_ID_FIELD_PATTERN.exec(content)
  if (field) return field[1]

  const hex = TRACE_ID_HEX_PATTERN.exec(content)
  if (hex) return hex[0]

  const uuid = TRACE_ID_UUID_PATTERN.exec(content)
  if (uuid) return uuid[0]

  return null
}

function scanBalancedJson(content: string, startIndex: number): string | null {
  const opener = content[startIndex]
  if (opener !== '{' && opener !== '[') return null

  const stack: string[] = []
  let inString = false
  let escaped = false

  for (let index = startIndex; index < content.length; index += 1) {
    const char = content[index]

    if (inString) {
      if (escaped) {
        escaped = false
      } else if (char === '\\') {
        escaped = true
      } else if (char === '"') {
        inString = false
      }
      continue
    }

    if (char === '"') {
      inString = true
      continue
    }

    if (char === '{' || char === '[') {
      stack.push(char)
      continue
    }

    if (char === '}' || char === ']') {
      const expected = char === '}' ? '{' : '['
      if (stack.pop() !== expected) return null
      if (stack.length === 0) return content.slice(startIndex, index + 1)
    }
  }

  return null
}

function unescapeJsonStrings(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value.map((item) => unescapeJsonStrings(item))
  }

  if (value && typeof value === 'object') {
    const result: Record<string, unknown> = {}
    for (const [key, item] of Object.entries(value)) {
      result[key] = unescapeJsonStrings(item)
    }
    return result
  }

  if (typeof value === 'string') {
    const trimmed = value.trim()
    const looksLikeObject = trimmed.startsWith('{') && trimmed.endsWith('}')
    const looksLikeArray = trimmed.startsWith('[') && trimmed.endsWith(']')
    if (looksLikeObject || looksLikeArray) {
      try {
        const parsed: unknown = JSON.parse(trimmed)
        if (parsed && typeof parsed === 'object') {
          return unescapeJsonStrings(parsed)
        }
      } catch {
        // Keep the original string when it is not valid JSON.
      }
    }
  }

  return value
}

export function extractJsonSnippet(content: string): JsonSnippet | null {
  for (let index = 0; index < content.length; index += 1) {
    const char = content[index]
    if (char !== '{' && char !== '[') continue

    const raw = scanBalancedJson(content, index)
    if (!raw) continue

    try {
      const parsed: unknown = JSON.parse(raw)
      if (!parsed || typeof parsed !== 'object') continue
      const unescaped = unescapeJsonStrings(parsed)
      return {
        raw,
        formatted: JSON.stringify(unescaped, null, 2),
      }
    } catch {
      // Not valid JSON yet; keep scanning for a later object/array.
    }
  }

  return null
}

export function buildFilterRegex(pattern: string, regex: boolean, caseInsensitive: boolean): RegExp | null {
  const trimmed = pattern.trim()
  if (!trimmed) return null

  const flags = `g${caseInsensitive ? 'i' : ''}`

  if (regex) {
    try {
      return new RegExp(trimmed, flags)
    } catch {
      return null
    }
  }

  const terms = trimmed
    .split('|')
    .map((term) => term.trim())
    .filter(Boolean)

  if (!terms.length) return null

  try {
    return new RegExp(terms.map(escapeRegExp).join('|'), flags)
  } catch {
    return null
  }
}

export function matchesLineFilter(content: string, opts: LineFilterOptions): boolean {
  if (opts.include.trim()) {
    const includeRegex = buildFilterRegex(opts.include, opts.regex, opts.caseInsensitive)
    if (includeRegex) {
      includeRegex.lastIndex = 0
      if (!includeRegex.test(content)) return false
    }
  }

  if (opts.exclude.trim()) {
    const excludeRegex = buildFilterRegex(opts.exclude, opts.regex, opts.caseInsensitive)
    if (excludeRegex) {
      excludeRegex.lastIndex = 0
      if (excludeRegex.test(content)) return false
    }
  }

  return true
}
