<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { copyText } from '../clipboard'
import { buildFilterRegex, detectLogLevel, extractJsonSnippet, extractTraceId, type JsonSnippet, type LogLevel } from '../domain/logFormat'
import { isCompressedKind, shortPath, type FileSource, type SearchHit, type SearchResponse, type TailEventPayload, type TailLine, type TailSnapshotResponse } from '../domain/logs'
import type { ThemeMode } from '../domain/theme'
import { shouldOpenResultFromClick } from '../resultInteraction'
import LogLineContent from './LogLineContent.vue'

type SubMode = 'tail' | 'grep'
type GrepScope = 200 | 500 | 1000 | 'all'

type DisplayRow = {
  key: string
  lineNo: number
  offset: number
  content: string
  isMatch: boolean
  context: boolean
  gapBefore: boolean
  gapLines: number
  dimmed: boolean
  level: LogLevel | null
  traceId: string | null
  json: JsonSnippet | null
}

type BaseRow = Omit<DisplayRow, 'level' | 'traceId' | 'json'>

const props = defineProps<{
  apiBase: string
  fileSources: FileSource[]
  theme: ThemeMode
}>()

const emit = defineEmits<{
  openAround: [hit: SearchHit]
  openJson: [payload: { title: string; raw: string; formatted: string }]
}>()

const FILE_STORAGE_KEY = 'logsearch:single-file-id'
const MAX_TAIL_LINES = 2000
const AUTO_SCROLL_THRESHOLD_PX = 48
const GREP_PAGE_SIZE = 50
const TAIL_INITIAL_OPTIONS = [50, 100, 200, 500]
const GREP_CONTEXT_OPTIONS = [0, 2, 5, 10]
const SCOPE_OPTIONS: Array<{ value: GrepScope; label: string }> = [
  { value: 200, label: '最近 200 行' },
  { value: 500, label: '最近 500 行' },
  { value: 1000, label: '最近 1000 行' },
  { value: 'all', label: '全部历史' },
]

function readStoredFileId(): string | null {
  try {
    return window.localStorage.getItem(FILE_STORAGE_KEY)
  } catch {
    return null
  }
}

function storeFileId(fileId: string) {
  try {
    window.localStorage.setItem(FILE_STORAGE_KEY, fileId)
  } catch {
    // Ignore storage failures (private mode, quota, ...).
  }
}

function pickDefaultFile(files: FileSource[], useStored: boolean): FileSource | null {
  if (!files.length) return null
  if (useStored) {
    const storedId = readStoredFileId()
    if (storedId) {
      const storedFile = files.find((file) => file.id === storedId)
      if (storedFile) return storedFile
    }
  }
  return files.find((file) => file.kind === 'hot') ?? files[0]
}

const initialFile = pickDefaultFile(props.fileSources, true)
const selectedFileId = ref(initialFile?.id ?? '')
const subMode = ref<SubMode>(initialFile && initialFile.kind !== 'hot' ? 'grep' : 'tail')
const fileDropdownOpen = ref(false)
const fileSelectorRef = ref<HTMLElement | null>(null)

const activeFile = computed<FileSource | null>(() => (
  props.fileSources.find((file) => file.id === selectedFileId.value) ?? null
))
const isHot = computed(() => activeFile.value?.kind === 'hot')

function selectFile(file: FileSource) {
  fileDropdownOpen.value = false
  if (file.id === selectedFileId.value) return
  selectedFileId.value = file.id
}

function switchToAllHistory() {
  grepScope.value = 'all'
  subMode.value = 'grep'
}

// ---------------------------------------------------------------------------
// Tail (-f) state
// ---------------------------------------------------------------------------

const tailInitialLines = ref(100)
const tailLines = ref<TailLine[]>([])
const tailPaused = ref(false)
const tailError = ref<string | null>(null)
const tailConnected = ref(false)
const tailInclude = ref('')
const tailExclude = ref('')
const tailRegex = ref(false)
const tailCaseInsensitive = ref(true)
const tailOnlyMatched = ref(true)
const tailWrap = ref(true)
const foldLongLines = ref(true)
const expandedRowKeys = ref<Set<string>>(new Set())
const LONG_LINE_THRESHOLD = 360

function isRowFoldable(row: DisplayRow) {
  return foldLongLines.value && row.content.length > LONG_LINE_THRESHOLD
}

function isRowFolded(row: DisplayRow) {
  return isRowFoldable(row) && !expandedRowKeys.value.has(row.key)
}

function toggleRowFold(row: DisplayRow) {
  const next = new Set(expandedRowKeys.value)
  if (next.has(row.key)) {
    next.delete(row.key)
  } else {
    next.add(row.key)
  }
  expandedRowKeys.value = next
}
const tailAutoScroll = ref(true)
const unreadCount = ref(0)
const tailOffsetValue = ref<number | null>(null)
const tailNextLineNoValue = ref<number | null>(null)

const tailViewportRef = ref<HTMLDivElement | null>(null)
const tailIncludeInputRef = ref<HTMLInputElement | null>(null)
const grepIncludeInputRef = ref<HTMLInputElement | null>(null)
const grepViewportRef = ref<HTMLDivElement | null>(null)

let tailEventSource: EventSource | null = null
let tailReconnectTimer: number | null = null
let tailRetries = 0
let programmaticScroll = false
let programmaticScrollTimer: number | null = null

const tailIncludeRegex = computed(() => buildFilterRegex(tailInclude.value, tailRegex.value, tailCaseInsensitive.value))
const tailExcludeRegex = computed(() => buildFilterRegex(tailExclude.value, tailRegex.value, tailCaseInsensitive.value))
const tailRegexInvalid = computed(() => (
  tailRegex.value && Boolean(tailInclude.value.trim()) && buildFilterRegex(tailInclude.value, true, tailCaseInsensitive.value) === null
))

function passesRegexes(content: string, include: RegExp | null, exclude: RegExp | null) {
  if (include) {
    include.lastIndex = 0
    if (!include.test(content)) return false
  }
  if (exclude) {
    exclude.lastIndex = 0
    if (exclude.test(content)) return false
  }
  return true
}

const jsonCache = new Map<string, JsonSnippet | null>()

function cachedJson(content: string): JsonSnippet | null {
  if (jsonCache.has(content)) return jsonCache.get(content) ?? null
  const snippet = extractJsonSnippet(content)
  if (jsonCache.size >= 4000) jsonCache.clear()
  jsonCache.set(content, snippet)
  return snippet
}

function decorateLine(row: BaseRow): DisplayRow {
  return {
    ...row,
    level: detectLogLevel(row.content),
    traceId: extractTraceId(row.content),
    json: cachedJson(row.content),
  }
}

const tailRows = computed<DisplayRow[]>(() => {
  const include = tailIncludeRegex.value
  const exclude = tailExcludeRegex.value
  const hasInclude = Boolean(tailInclude.value.trim())
  const rows: DisplayRow[] = []

  for (const line of tailLines.value) {
    if (exclude) {
      exclude.lastIndex = 0
      if (exclude.test(line.content)) continue
    }
    let matchedInclude = true
    if (include) {
      include.lastIndex = 0
      matchedInclude = include.test(line.content)
    }
    if (tailOnlyMatched.value && !matchedInclude) continue
    rows.push(decorateLine({
      key: `tail-${line.offset}-${line.lineNo}`,
      lineNo: line.lineNo,
      offset: line.offset,
      content: line.content,
      isMatch: matchedInclude,
      context: false,
      gapBefore: false,
      gapLines: 0,
      dimmed: hasInclude && !matchedInclude,
    }))
  }

  return rows
})

const tailShownCount = computed(() => tailRows.value.length)
const tailTotalCount = computed(() => tailLines.value.length)

function closeTailSource() {
  if (tailReconnectTimer !== null) {
    window.clearTimeout(tailReconnectTimer)
    tailReconnectTimer = null
  }
  if (tailEventSource) {
    tailEventSource.close()
    tailEventSource = null
  }
  tailConnected.value = false
}

function connectTail(isReconnect = false) {
  closeTailSource()

  const file = activeFile.value
  if (subMode.value !== 'tail' || !file || file.kind !== 'hot' || !file.exists || tailPaused.value) return
  if (!isReconnect) tailRetries = 0

  const params = new URLSearchParams({
    fileId: file.id,
    lines: String(tailInitialLines.value),
  })
  if (tailOffsetValue.value !== null && tailNextLineNoValue.value !== null) {
    params.set('offset', String(tailOffsetValue.value))
    params.set('nextLineNo', String(tailNextLineNoValue.value))
  }

  const source = new EventSource(`${props.apiBase}/api/tail?${params.toString()}`)
  tailEventSource = source

  source.addEventListener('open', () => {
    if (tailEventSource !== source) return
    tailConnected.value = true
    tailError.value = null
    tailRetries = 0
  })

  source.addEventListener('tail', (event) => {
    if (tailEventSource !== source) return
    try {
      const payload = JSON.parse((event as MessageEvent).data) as TailEventPayload
      tailOffsetValue.value = payload.offset
      tailNextLineNoValue.value = payload.nextLineNo
      tailError.value = null
      if (payload.lines.length) {
        tailLines.value = [...tailLines.value, ...payload.lines].slice(-MAX_TAIL_LINES)
        if (!tailAutoScroll.value) {
          const unseen = payload.lines.filter((line) => {
            if (tailExcludeRegex.value) {
              tailExcludeRegex.value.lastIndex = 0
              if (tailExcludeRegex.value.test(line.content)) return false
            }
            if (tailOnlyMatched.value && tailIncludeRegex.value) {
              tailIncludeRegex.value.lastIndex = 0
              return tailIncludeRegex.value.test(line.content)
            }
            return true
          }).length
          unreadCount.value += unseen
        }
      }
    } catch {
      tailError.value = 'Tail 数据解析失败'
    }
  })

  source.addEventListener('error', (event) => {
    if (tailEventSource !== source) return
    const data = (event as MessageEvent).data
    closeTailSource()

    if (data) {
      try {
        const payload = JSON.parse(data) as { error?: string }
        tailError.value = payload.error ? `Tail 错误：${payload.error}` : 'Tail 连接出错'
      } catch {
        tailError.value = 'Tail 连接出错'
      }
      return
    }

    if (tailRetries < 3) {
      tailRetries += 1
      tailError.value = 'Tail 连接已中断，正在重连…'
      tailReconnectTimer = window.setTimeout(() => {
        tailReconnectTimer = null
        connectTail(true)
      }, 1500)
    } else {
      tailError.value = 'Tail 连接失败，请检查后端服务后点击“继续”重试'
    }
  })
}

function resetTailState() {
  closeTailSource()
  tailLines.value = []
  tailOffsetValue.value = null
  tailNextLineNoValue.value = null
  tailPaused.value = false
  tailAutoScroll.value = true
  unreadCount.value = 0
  tailError.value = null
  tailRetries = 0
}

function restartTail() {
  resetTailState()
  if (subMode.value === 'tail') connectTail()
}

function changeTailInitialLines(event: Event) {
  const nextLines = Number((event.target as HTMLSelectElement).value)
  if (!Number.isFinite(nextLines) || nextLines === tailInitialLines.value) return
  tailInitialLines.value = nextLines
  restartTail()
}

function toggleTailPaused() {
  tailPaused.value = !tailPaused.value
}

function clearTail() {
  tailLines.value = []
  unreadCount.value = 0
}

function scrollTailToBottom() {
  const viewport = tailViewportRef.value
  if (!viewport) return
  viewport.scrollTop = viewport.scrollHeight
}

function handleTailScroll() {
  if (programmaticScroll) return
  const viewport = tailViewportRef.value
  if (!viewport) return
  const distance = viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight
  if (distance <= AUTO_SCROLL_THRESHOLD_PX) {
    if (!tailAutoScroll.value) {
      tailAutoScroll.value = true
      unreadCount.value = 0
    }
  } else if (tailAutoScroll.value) {
    tailAutoScroll.value = false
  }
}

function jumpToBottom() {
  const viewport = tailViewportRef.value
  tailAutoScroll.value = true
  unreadCount.value = 0
  if (!viewport) return

  programmaticScroll = true
  if (programmaticScrollTimer !== null) window.clearTimeout(programmaticScrollTimer)
  viewport.scrollTo({ top: viewport.scrollHeight, behavior: 'smooth' })
  programmaticScrollTimer = window.setTimeout(() => {
    programmaticScroll = false
    programmaticScrollTimer = null
    if (tailAutoScroll.value) scrollTailToBottom()
  }, 420)
}

watch(tailPaused, (paused) => {
  if (paused) {
    closeTailSource()
  } else {
    tailError.value = null
    connectTail()
  }
})

watch(tailAutoScroll, (enabled) => {
  if (!enabled) return
  unreadCount.value = 0
  void nextTick(scrollTailToBottom)
})

watch([() => tailLines.value.length, () => tailRows.value.length], async () => {
  if (subMode.value !== 'tail' || !tailAutoScroll.value) return
  await nextTick()
  scrollTailToBottom()
})

// ---------------------------------------------------------------------------
// Grep (tail -n | grep) state
// ---------------------------------------------------------------------------

const grepScope = ref<GrepScope>(200)
const grepInclude = ref('')
const grepExclude = ref('')
const grepRegex = ref(false)
const grepCaseInsensitive = ref(true)
const grepContextRows = ref(0)
const grepNewestFirst = ref(true)
const grepWrap = ref(true)
const grepSnapshot = ref<TailSnapshotResponse | null>(null)
const grepSnapshotLoading = ref(false)
const grepSnapshotError = ref<string | null>(null)
const grepSearch = ref<SearchResponse | null>(null)
const grepSearchLoading = ref(false)
const grepSearchLoadingMore = ref(false)
const grepSearchError = ref<string | null>(null)

const grepSnapshotCache = new Map<string, TailSnapshotResponse>()
let grepRequestToken = 0
let grepLoadedFileId = ''
let grepLoadedScope: GrepScope | null = null

const grepIncludeRegex = computed(() => buildFilterRegex(grepInclude.value, grepRegex.value, grepCaseInsensitive.value))
const grepExcludeRegex = computed(() => buildFilterRegex(grepExclude.value, grepRegex.value, grepCaseInsensitive.value))
const grepRegexInvalid = computed(() => (
  grepRegex.value && Boolean(grepInclude.value.trim()) && buildFilterRegex(grepInclude.value, true, grepCaseInsensitive.value) === null
))

const isAllScope = computed(() => grepScope.value === 'all')
const grepActionLabel = computed(() => (isAllScope.value ? '检索' : '刷新'))

const grepFilteredHits = computed(() => {
  if (!isAllScope.value) return []
  const include = grepIncludeRegex.value
  const exclude = grepExcludeRegex.value
  return (grepSearch.value?.hits ?? []).filter((hit) => passesRegexes(hit.content, include, exclude))
})

const grepSnapshotRows = computed<DisplayRow[]>(() => {
  if (isAllScope.value) return []
  const snapshot = grepSnapshot.value
  if (!snapshot?.lines.length) return []

  const include = grepIncludeRegex.value
  const exclude = grepExcludeRegex.value
  const lines = snapshot.lines
  const matchedIndices: number[] = []

  for (let index = 0; index < lines.length; index += 1) {
    if (passesRegexes(lines[index].content, include, exclude)) matchedIndices.push(index)
  }
  if (!matchedIndices.length) return []

  const context = grepContextRows.value
  const ranges: Array<{ start: number; end: number }> = []
  for (const index of matchedIndices) {
    const start = Math.max(0, index - context)
    const end = Math.min(lines.length - 1, index + context)
    const last = ranges[ranges.length - 1]
    if (last && start <= last.end + 1) {
      last.end = Math.max(last.end, end)
    } else {
      ranges.push({ start, end })
    }
  }

  const matchedSet = new Set(matchedIndices)
  const orderedRanges = grepNewestFirst.value ? [...ranges].reverse() : ranges
  const rows: DisplayRow[] = []
  let previousBoundary = -1

  for (const range of orderedRanges) {
    for (let index = range.start; index <= range.end; index += 1) {
      const line = lines[index]
      const isFirst = index === range.start
      const hasGap = isFirst && previousBoundary >= 0
      const gapLines = !hasGap
        ? 0
        : grepNewestFirst.value
          ? Math.max(0, previousBoundary - range.end - 1)
          : Math.max(0, range.start - previousBoundary - 1)
      const matched = matchedSet.has(index)
      rows.push(decorateLine({
        key: `snap-${line.offset}-${line.lineNo}`,
        lineNo: line.lineNo,
        offset: line.offset,
        content: line.content,
        isMatch: matched,
        context: !matched,
        gapBefore: hasGap,
        gapLines,
        dimmed: false,
      }))
    }
    previousBoundary = grepNewestFirst.value ? range.start : range.end
  }

  return rows
})

const grepAllRows = computed<DisplayRow[]>(() => {
  if (!isAllScope.value) return []
  const hits = grepFilteredHits.value
  if (!hits.length) return []

  type LineEntry = { lineNo: number; offset: number; content: string; isMatch: boolean }
  const lineMap = new Map<number, LineEntry>()
  const ranges: Array<{ start: number; end: number }> = []

  for (const hit of hits) {
    const contextLines = hit.context?.length
      ? hit.context
      : [{ lineNo: hit.lineNo, offset: hit.offset, content: hit.content }]
    let min = Number.POSITIVE_INFINITY
    let max = Number.NEGATIVE_INFINITY

    for (const line of contextLines) {
      const isCenter = line.lineNo === hit.lineNo
      const existing = lineMap.get(line.lineNo)
      if (!existing) {
        lineMap.set(line.lineNo, {
          lineNo: line.lineNo,
          offset: line.lineNo === hit.lineNo ? hit.offset : line.offset,
          content: isCenter ? hit.content : line.content,
          isMatch: isCenter,
        })
      } else {
        if (isCenter) {
          existing.isMatch = true
          existing.content = hit.content
          existing.offset = hit.offset
        }
      }
      if (line.lineNo < min) min = line.lineNo
      if (line.lineNo > max) max = line.lineNo
    }

    if (Number.isFinite(min) && Number.isFinite(max)) {
      ranges.push({ start: min, end: max })
    }
  }

  if (!ranges.length) return []

  ranges.sort((left, right) => left.start - right.start)
  const merged: Array<{ start: number; end: number }> = []
  for (const range of ranges) {
    const last = merged[merged.length - 1]
    if (last && range.start <= last.end + 1) {
      last.end = Math.max(last.end, range.end)
    } else {
      merged.push({ ...range })
    }
  }

  const descending = [...merged].sort((left, right) => right.start - left.start)
  const rows: DisplayRow[] = []
  let previousClusterStart: number | null = null

  for (const cluster of descending) {
    const gapFromPrevious = previousClusterStart !== null
      ? Math.max(0, previousClusterStart - cluster.end - 1)
      : 0
    let firstRow = true
    let previousLineNo: number | null = null

    for (let lineNo = cluster.start; lineNo <= cluster.end; lineNo += 1) {
      const entry = lineMap.get(lineNo)
      if (!entry) continue

      let gapBefore = false
      let gapLines = 0
      if (previousLineNo === null) {
        if (previousClusterStart !== null) {
          gapBefore = true
          gapLines = gapFromPrevious
        }
      } else if (lineNo !== previousLineNo + 1) {
        gapBefore = true
        gapLines = lineNo - previousLineNo - 1
      }

      rows.push(decorateLine({
        key: `all-${entry.offset}-${entry.lineNo}`,
        lineNo: entry.lineNo,
        offset: entry.offset,
        content: entry.content,
        isMatch: entry.isMatch,
        context: !entry.isMatch,
        gapBefore,
        gapLines,
        dimmed: false,
      }))
      firstRow = false
      previousLineNo = lineNo
    }

    if (!firstRow) {
      previousClusterStart = cluster.start
    }
  }

  return rows
})

const grepRows = computed<DisplayRow[]>(() => (
  isAllScope.value ? grepAllRows.value : grepSnapshotRows.value
))
const grepSnapshotMatchedCount = computed(() => (
  grepSnapshotRows.value.reduce((count, row) => count + (row.isMatch ? 1 : 0), 0)
))
const grepSnapshotTotal = computed(() => grepSnapshot.value?.lines.length ?? 0)
const grepLoading = computed(() => (isAllScope.value ? grepSearchLoading.value : grepSnapshotLoading.value))
const grepError = computed(() => (isAllScope.value ? grepSearchError.value : grepSnapshotError.value))
const grepStatusText = computed(() => {
  if (isAllScope.value) {
    if (grepSearchLoading.value) return '检索中…'
    if (grepSearchError.value) return '检索失败'
    const search = grepSearch.value
    if (!search) return ''
    const more = search.hasNext ? '+' : ''
    const contextText = grepContextRows.value > 0 ? ` · 显示 ${grepRows.value.length} 行` : ''
    return `匹配 ${grepFilteredHits.value.length}${more} 行${contextText} · ${search.elapsedMs} ms`
  }
  if (grepSnapshotLoading.value) return '加载中…'
  if (grepSnapshotError.value) return '加载失败'
  if (!grepSnapshot.value) return ''
  const contextText = grepContextRows.value > 0 ? ` · 显示 ${grepRows.value.length} 行` : ''
  return `匹配 ${grepSnapshotMatchedCount.value} 行 / 共 ${grepSnapshotTotal.value} 行${contextText}`
})

function escapeRegExp(value: string) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

function buildServerGrepQuery() {
  const include = grepInclude.value
  const trimmed = include.trim()
  if (!trimmed) return { query: '', regex: grepRegex.value }

  if (!grepRegex.value && trimmed.includes('|')) {
    const terms = trimmed.split('|').map((term) => term.trim()).filter(Boolean)
    if (terms.length > 1) {
      return { query: terms.map(escapeRegExp).join('|'), regex: true }
    }
  }

  return { query: include, regex: grepRegex.value }
}

async function loadGrepScope(force: boolean) {
  const fileId = selectedFileId.value
  if (!fileId) return

  grepSnapshotError.value = null
  grepSearchError.value = null

  if (isAllScope.value) {
    await runGrepSearch(null, true)
    return
  }

  const lines = grepScope.value as 200 | 500 | 1000
  const cacheKey = `${fileId}:${lines}`
  const cached = !force ? grepSnapshotCache.get(cacheKey) : undefined
  if (cached) {
    grepRequestToken += 1
    grepSnapshotLoading.value = false
    grepSnapshot.value = cached
    return
  }

  const token = ++grepRequestToken
  grepSnapshot.value = null
  grepSnapshotLoading.value = true
  try {
    const response = await fetch(`${props.apiBase}/api/tail/snapshot?fileId=${encodeURIComponent(fileId)}&lines=${lines}`)
    if (!response.ok) throw new Error(`HTTP ${response.status}`)
    const payload = (await response.json()) as TailSnapshotResponse
    grepSnapshotCache.set(cacheKey, payload)
    if (token !== grepRequestToken) return
    grepSnapshot.value = payload
  } catch (err) {
    if (token !== grepRequestToken) return
    grepSnapshot.value = null
    grepSnapshotError.value = err instanceof Error ? err.message : '加载快照失败'
  } finally {
    if (token === grepRequestToken) grepSnapshotLoading.value = false
  }
}

async function runGrepSearch(cursor: string | null, reset: boolean) {
  const fileId = selectedFileId.value
  if (!fileId) return

  if (reset && grepRegex.value && grepInclude.value.trim() && !buildFilterRegex(grepInclude.value, true, grepCaseInsensitive.value)) {
    grepRequestToken += 1
    grepSearchLoading.value = false
    grepSearchLoadingMore.value = false
    grepSearch.value = null
    grepSearchError.value = '正则表达式无效'
    return
  }

  const token = reset ? ++grepRequestToken : grepRequestToken
  if (reset) {
    grepSearchError.value = null
    grepSearch.value = null
    grepSearchLoading.value = true
    grepSearchLoadingMore.value = false
  } else {
    grepSearchLoadingMore.value = true
  }

  try {
    const serverQuery = buildServerGrepQuery()
    const response = await fetch(`${props.apiBase}/api/search`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        query: serverQuery.query,
        regex: serverQuery.regex,
        caseInsensitive: grepCaseInsensitive.value,
        wholeWord: false,
        limit: GREP_PAGE_SIZE,
        cursor,
        fileIds: [fileId],
        contextBefore: grepContextRows.value,
        contextAfter: grepContextRows.value,
      }),
    })
    if (!response.ok) throw new Error(`HTTP ${response.status}`)
    const payload = (await response.json()) as SearchResponse
    if (token !== grepRequestToken) return

    if (reset) {
      grepSearch.value = payload
    } else {
      const current = grepSearch.value
      grepSearch.value = current
        ? {
            ...payload,
            hits: [...current.hits, ...payload.hits],
            total: current.hits.length + payload.hits.length,
          }
        : payload
    }
  } catch (err) {
    if (reset && token !== grepRequestToken) return
    grepSearchError.value = err instanceof Error ? err.message : '检索失败'
  } finally {
    if (reset) {
      if (token === grepRequestToken) grepSearchLoading.value = false
    } else {
      grepSearchLoadingMore.value = false
    }
  }
}

function loadMoreGrep() {
  const current = grepSearch.value
  if (!current?.hasNext || !current.nextCursor || grepSearchLoading.value || grepSearchLoadingMore.value) return
  void runGrepSearch(current.nextCursor, false)
}

function refreshGrep() {
  if (isAllScope.value) {
    void runGrepSearch(null, true)
  } else {
    void loadGrepScope(true)
  }
}

function ensureGrepLoaded() {
  const fileId = selectedFileId.value
  if (!fileId || subMode.value !== 'grep') return
  if (grepLoadedFileId === fileId && grepLoadedScope === grepScope.value) return
  grepLoadedFileId = fileId
  grepLoadedScope = grepScope.value
  void loadGrepScope(false)
}

// ---------------------------------------------------------------------------
// Row actions & interactions
// ---------------------------------------------------------------------------

const copiedRowKey = ref<string | null>(null)
let copiedTimer: number | null = null
let rowPointerDown: { x: number; y: number } | null = null

function rememberRowPointer(event: PointerEvent) {
  rowPointerDown = { x: event.clientX, y: event.clientY }
}

function buildHit(row: DisplayRow): SearchHit | null {
  const file = activeFile.value
  if (!file) return null
  return {
    fileId: file.id,
    path: file.path,
    lineNo: row.lineNo,
    offset: row.offset,
    score: 1,
    kind: file.kind,
    content: row.content,
    before: [],
    after: [],
    context: [],
  }
}

function handleRowClick(row: DisplayRow, event: MouseEvent) {
  const hit = buildHit(row)
  if (!hit) return
  if (!shouldOpenResultFromClick({
    hasTextSelection: Boolean(window.getSelection()?.toString()),
    pointerDown: rowPointerDown,
    pointerUp: { x: event.clientX, y: event.clientY },
  })) return
  emit('openAround', hit)
}

function contextForRow(row: DisplayRow) {
  const hit = buildHit(row)
  if (hit) emit('openAround', hit)
}

function openRowJson(row: DisplayRow) {
  if (!row.json) return
  const file = activeFile.value
  emit('openJson', {
    title: `${file?.id ?? 'log'} · 第 ${row.lineNo} 行`,
    raw: row.json.raw,
    formatted: row.json.formatted,
  })
}

function shortTrace(traceId: string) {
  return traceId.length > 12 ? `${traceId.slice(0, 8)}…` : traceId
}

function fillGrepInput(traceId: string) {
  if (subMode.value === 'tail') {
    tailInclude.value = traceId
    void nextTick(() => tailIncludeInputRef.value?.focus())
    return
  }

  grepInclude.value = traceId
  if (isAllScope.value) {
    void runGrepSearch(null, true)
  } else {
    void nextTick(() => grepIncludeInputRef.value?.focus())
  }
}

function fillRowTrace(row: DisplayRow) {
  if (row.traceId) fillGrepInput(row.traceId)
}

async function copyRow(row: DisplayRow) {
  const ok = await copyText(row.content)
  if (!ok) return
  copiedRowKey.value = row.key
  if (copiedTimer !== null) window.clearTimeout(copiedTimer)
  copiedTimer = window.setTimeout(() => {
    copiedRowKey.value = null
    copiedTimer = null
  }, 1400)
}

// ---------------------------------------------------------------------------
// Global shortcuts and lifecycle
// ---------------------------------------------------------------------------

function isTypingTarget(target: EventTarget | null) {
  if (!(target instanceof HTMLElement)) return false
  const tag = target.tagName
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable
}

function focusIncludeInput() {
  if (subMode.value === 'tail') {
    tailIncludeInputRef.value?.focus()
  } else {
    grepIncludeInputRef.value?.focus()
  }
}

function handleGlobalKeydown(event: KeyboardEvent) {
  if (event.key === '/' && !event.metaKey && !event.ctrlKey && !event.altKey) {
    if (isTypingTarget(event.target)) return
    if (document.querySelector('.jsonModalOverlay, .previewOverlay, .tailOverlay')) return
    event.preventDefault()
    focusIncludeInput()
    return
  }

  if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === 'l') {
    if (subMode.value === 'tail') {
      event.preventDefault()
      clearTail()
    }
    return
  }

  if (event.key === 'Escape') {
    if (fileDropdownOpen.value) {
      fileDropdownOpen.value = false
      return
    }
    const active = document.activeElement
    if (active instanceof HTMLElement) active.blur()
    rowPointerDown = null
  }
}

function handleDocumentMouseDown(event: MouseEvent) {
  if (!fileDropdownOpen.value) return
  if (!fileSelectorRef.value?.contains(event.target as Node)) {
    fileDropdownOpen.value = false
  }
}

watch(() => props.fileSources, (files) => {
  if (!files.length) {
    selectedFileId.value = ''
    return
  }
  if (!files.some((file) => file.id === selectedFileId.value)) {
    const next = pickDefaultFile(files, false)
    selectedFileId.value = next?.id ?? ''
  }
})

watch(selectedFileId, (fileId) => {
  if (!fileId) return
  storeFileId(fileId)
  resetTailState()
  if (subMode.value === 'tail') connectTail()
})

watch(subMode, async (mode) => {
  if (mode === 'tail') {
    if (activeFile.value?.kind === 'hot' && activeFile.value.exists) {
      connectTail()
    } else {
      closeTailSource()
    }
    if (tailAutoScroll.value) {
      await nextTick()
      scrollTailToBottom()
    }
  } else {
    closeTailSource()
  }
})

watch([selectedFileId, grepScope, subMode], ([fileId, , mode]) => {
  if (mode !== 'grep') return
  if (!fileId) {
    grepLoadedFileId = ''
    grepLoadedScope = null
    return
  }
  ensureGrepLoaded()
})

watch([selectedFileId, grepScope], async () => {
  await nextTick()
  if (grepViewportRef.value) grepViewportRef.value.scrollTop = 0
})

onMounted(() => {
  document.addEventListener('mousedown', handleDocumentMouseDown)
  window.addEventListener('keydown', handleGlobalKeydown)
  if (subMode.value === 'grep') {
    ensureGrepLoaded()
  } else if (activeFile.value?.kind === 'hot' && activeFile.value.exists) {
    connectTail()
  }
})

onBeforeUnmount(() => {
  document.removeEventListener('mousedown', handleDocumentMouseDown)
  window.removeEventListener('keydown', handleGlobalKeydown)
  closeTailSource()
  if (copiedTimer !== null) window.clearTimeout(copiedTimer)
  if (programmaticScrollTimer !== null) window.clearTimeout(programmaticScrollTimer)
})
</script>

<template>
  <section class="singleNodeView" :data-theme="theme">
    <header class="terminalHeader">
      <div ref="fileSelectorRef" class="fileSelector">
        <button
          type="button"
          class="fileSelectorTrigger"
          :class="{ open: fileDropdownOpen }"
          :title="activeFile?.path"
          aria-haspopup="listbox"
          :aria-expanded="fileDropdownOpen"
          @click="fileDropdownOpen = !fileDropdownOpen"
        >
          <span
            class="statusDot"
            :class="{
              live: activeFile?.kind === 'hot' && activeFile?.exists,
              missing: activeFile && !activeFile.exists,
              idle: !activeFile,
            }"
            aria-hidden="true"
          />
          <span v-if="activeFile" class="fileSelectorText">
            <span class="fileSelectorId">{{ activeFile.id }}</span>
            <span class="fileSelectorName">{{ shortPath(activeFile.path) }}</span>
          </span>
          <span v-else class="fileSelectorText fileSelectorPlaceholder">未选择文件</span>
          <span class="fileSelectorChevron" aria-hidden="true">⌄</span>
        </button>

        <div v-if="fileDropdownOpen" class="fileDropdown" role="listbox" aria-label="选择日志文件">
          <div v-if="!fileSources.length" class="fileDropdownEmpty">暂无日志文件</div>
          <button
            v-for="file in fileSources"
            :key="file.id"
            type="button"
            class="fileDropdownItem"
            :class="{ active: file.id === selectedFileId }"
            role="option"
            :aria-selected="file.id === selectedFileId"
            @click="selectFile(file)"
          >
            <span
              class="statusDot"
              :class="{ live: file.kind === 'hot' && file.exists, missing: !file.exists }"
              aria-hidden="true"
            />
            <span class="fileDropdownMain">
              <span class="fileDropdownTitle">
                <strong>{{ file.id }}</strong>
                <span class="fileDropdownName">{{ shortPath(file.path) }}</span>
              </span>
              <span class="fileDropdownPath">{{ file.path }}</span>
            </span>
            <span class="kindPill" :class="{ compressed: isCompressedKind(file.kind) }">{{ file.kind }}</span>
          </button>
        </div>
      </div>

      <div class="subModeSwitch" role="tablist" aria-label="终端子模式">
        <span
          class="subModeIndicator"
          :style="{ transform: subMode === 'tail' ? 'translateX(0)' : 'translateX(100%)' }"
          aria-hidden="true"
        />
        <button
          type="button"
          role="tab"
          :aria-selected="subMode === 'tail'"
          :class="{ active: subMode === 'tail' }"
          @click="subMode = 'tail'"
        >
          <code>tail -f</code>
          <span>实时追踪</span>
        </button>
        <button
          type="button"
          role="tab"
          :aria-selected="subMode === 'grep'"
          :class="{ active: subMode === 'grep' }"
          @click="subMode = 'grep'"
        >
          <code>tail -n | grep</code>
          <span>检索</span>
        </button>
      </div>
    </header>

    <template v-if="subMode === 'tail'">
      <div v-if="!activeFile" class="singleHint">
        <div class="singleHintIcon">⌁</div>
        <strong>尚未选择日志文件</strong>
        <p>请先在左上角选择一个日志文件，或切回多节点检索。</p>
      </div>

      <div v-else-if="!isHot || !activeFile.exists" class="singleHint">
        <div class="singleHintIcon">{{ isHot ? '!' : '⌁' }}</div>
        <strong>{{ isHot ? '日志文件当前不存在' : `${activeFile.kind} 文件不支持实时追踪` }}</strong>
        <p v-if="isHot">文件尚未生成或已被轮转，可切换到 <code>tail -n | grep</code> 检索历史内容。</p>
        <p v-else>
          当前选中的是 {{ activeFile.kind }} 日志，<code>tail -f</code> 只能追踪实时写入的 hot 文件。
          可以切换到 <code>tail -n | grep</code> 检索，或直接使用全部历史。
        </p>
        <div class="singleHintActions">
          <button type="button" class="primaryButton" @click="subMode = 'grep'">切换到 tail -n | grep</button>
          <button type="button" class="ghostButton" @click="switchToAllHistory">全部历史检索</button>
        </div>
      </div>

      <template v-else>
        <div class="terminalToolbar tailToolbar">
          <div class="toolbarRow">
            <label class="grepField includeField">
              <span class="grepFieldLabel">grep</span>
              <input
                ref="tailIncludeInputRef"
                v-model="tailInclude"
                type="text"
                placeholder="关键字或正则，支持 | 或"
                spellcheck="false"
                autocomplete="off"
                aria-label="包含过滤"
              >
              <kbd v-if="!tailInclude" class="fieldHint">/</kbd>
              <button v-else type="button" class="fieldClear" aria-label="清空包含过滤" @click.prevent="tailInclude = ''">×</button>
            </label>
            <label class="grepField excludeField">
              <span class="grepFieldLabel">grep -v</span>
              <input
                v-model="tailExclude"
                type="text"
                placeholder="排除，如 taskAtTime|unread"
                spellcheck="false"
                autocomplete="off"
                aria-label="排除过滤"
              >
              <button v-if="tailExclude" type="button" class="fieldClear" aria-label="清空排除过滤" @click.prevent="tailExclude = ''">×</button>
            </label>
            <div class="toolbarSpacer" />
            <div class="toolbarActions">
              <select class="toolSelect" :value="tailInitialLines" aria-label="初始行数" @change="changeTailInitialLines">
                <option v-for="value in TAIL_INITIAL_OPTIONS" :key="value" :value="value">初始 {{ value }} 行</option>
              </select>
              <button type="button" class="toolButton" title="清屏 (Ctrl+L)" @click="clearTail">清屏</button>
              <button type="button" class="toolButton" :class="{ active: tailPaused }" @click="toggleTailPaused">
                {{ tailPaused ? '继续' : '暂停' }}
              </button>
            </div>
          </div>

          <div class="toolbarRow secondRow">
            <div class="toggleGroup">
              <button type="button" class="pillToggle" :class="{ active: tailRegex }" :aria-pressed="tailRegex" @click="tailRegex = !tailRegex">正则</button>
              <button type="button" class="pillToggle" :class="{ active: tailCaseInsensitive }" :aria-pressed="tailCaseInsensitive" @click="tailCaseInsensitive = !tailCaseInsensitive">忽略大小写</button>
              <button
                type="button"
                class="pillToggle"
                :class="{ active: tailOnlyMatched }"
                :aria-pressed="tailOnlyMatched"
                :title="tailOnlyMatched ? '只显示匹配行' : '显示全部行并高亮匹配'"
                @click="tailOnlyMatched = !tailOnlyMatched"
              >
                {{ tailOnlyMatched ? '仅看匹配' : '仅高亮' }}
              </button>
              <button type="button" class="pillToggle" :class="{ active: tailWrap }" :aria-pressed="tailWrap" @click="tailWrap = !tailWrap">自动换行</button>
              <button type="button" class="pillToggle" :class="{ active: foldLongLines }" :aria-pressed="foldLongLines" @click="foldLongLines = !foldLongLines">长行折叠</button>
              <span v-if="tailRegexInvalid" class="filterWarning">正则无效</span>
            </div>
            <div class="toolbarSpacer" />
            <div class="tailMeta">
              <span class="liveStatus" :class="{ paused: tailPaused || !tailConnected }">
                <span class="statusDot" :class="{ live: tailConnected && !tailPaused, idle: !tailConnected || tailPaused }" aria-hidden="true" />
                {{ tailPaused ? '已暂停' : tailConnected ? '实时连接' : '连接中' }}
              </span>
              <span class="lineCounter">显示 {{ tailShownCount }} / 总 {{ tailTotalCount }} 行</span>
            </div>
          </div>
        </div>

        <div v-if="tailError" class="singleErrorBanner">{{ tailError }}</div>

        <div class="terminalViewportWrap">
          <div
            ref="tailViewportRef"
            class="terminalViewport"
            :class="{ wrapLines: tailWrap }"
            @scroll.passive="handleTailScroll"
          >
            <template v-if="tailRows.length">
              <div
                v-for="row in tailRows"
                :key="row.key"
                class="terminalRow"
                :class="[{ dimmedRow: row.dimmed, foldedRow: isRowFolded(row) }, row.level ? 'level-' + row.level : '']"
                @pointerdown="rememberRowPointer"
                @click="handleRowClick(row, $event)"
              >
                <span class="lineNumber">{{ row.lineNo }}</span>
                <div class="terminalRowMain">
                  <code><LogLineContent :content="row.content" :pattern="tailIncludeRegex" /></code>
                  <button
                    v-if="isRowFoldable(row)"
                    type="button"
                    class="foldToggleInline"
                    @click.stop="toggleRowFold(row)"
                  >
                    {{ isRowFolded(row) ? `展开全文 (${row.content.length} 字符)` : '收起长行' }}
                  </button>
                  <div class="rowActions" @click.stop>
                    <button type="button" class="rowActionButton" title="查看上下文" @click="contextForRow(row)">上下文</button>
                    <button v-if="row.json" type="button" class="rowActionButton jsonAction" title="查看格式化 JSON" @click="openRowJson(row)">{ } JSON</button>
                    <button
                      v-if="row.traceId"
                      type="button"
                      class="tracePill"
                      :title="'用 TraceId 过滤: ' + row.traceId"
                      @click="fillRowTrace(row)"
                    >
                      Trace {{ shortTrace(row.traceId) }}
                    </button>
                    <button
                      type="button"
                      class="rowActionButton"
                      :class="{ done: copiedRowKey === row.key }"
                      @click="copyRow(row)"
                    >
                      {{ copiedRowKey === row.key ? '已复制' : '复制' }}
                    </button>
                  </div>
                </div>
              </div>
            </template>
            <div v-else class="terminalEmpty">
              <template v-if="tailPaused && !tailLines.length">
                <span class="emptyGlyph">⏸</span>
                <span>追踪已暂停，点击“继续”恢复实时日志。</span>
              </template>
              <template v-else-if="tailLines.length && tailShownCount === 0">
                <span class="emptyGlyph">∅</span>
                <span>当前过滤条件下没有匹配的日志行。</span>
              </template>
              <template v-else>
                <span class="emptyGlyph cursorGlyph">▍</span>
                <span>{{ tailConnected ? '等待新的日志输出…' : '正在连接实时日志流…' }}</span>
              </template>
            </div>
          </div>

          <button v-if="!tailAutoScroll" type="button" class="scrollToBottom" @click="jumpToBottom">
            ↓ 回到底部<span v-if="unreadCount > 0"> (+{{ unreadCount }})</span>
          </button>
        </div>
      </template>
    </template>

    <template v-else>
      <div class="terminalToolbar grepToolbar">
        <div class="toolbarRow scopeRow">
          <div class="scopePills" role="group" aria-label="检索范围">
            <button
              v-for="option in SCOPE_OPTIONS"
              :key="option.value"
              type="button"
              class="scopePill"
              :class="{ active: grepScope === option.value }"
              :aria-pressed="grepScope === option.value"
              @click="grepScope = option.value"
            >
              {{ option.label }}
            </button>
          </div>
          <div class="toolbarSpacer" />
          <span class="grepStatus">{{ grepStatusText }}</span>
        </div>

        <div class="toolbarRow">
          <label class="grepField includeField">
            <span class="grepFieldLabel">grep</span>
            <input
              ref="grepIncludeInputRef"
              v-model="grepInclude"
              type="text"
              placeholder="关键字或正则，支持 | 或"
              spellcheck="false"
              autocomplete="off"
              aria-label="包含过滤"
              @keydown.enter.prevent="refreshGrep"
            >
            <kbd v-if="!grepInclude" class="fieldHint">/</kbd>
            <button v-else type="button" class="fieldClear" aria-label="清空包含过滤" @click.prevent="grepInclude = ''">×</button>
          </label>
          <label class="grepField excludeField">
            <span class="grepFieldLabel">grep -v</span>
            <input
              v-model="grepExclude"
              type="text"
              placeholder="排除，如 taskAtTime|unread"
              spellcheck="false"
              autocomplete="off"
              aria-label="排除过滤"
              @keydown.enter.prevent="refreshGrep"
            >
            <button v-if="grepExclude" type="button" class="fieldClear" aria-label="清空排除过滤" @click.prevent="grepExclude = ''">×</button>
          </label>
          <div class="toolbarSpacer" />
          <div class="toolbarActions">
            <button type="button" class="pillToggle" :class="{ active: grepRegex }" :aria-pressed="grepRegex" @click="grepRegex = !grepRegex">正则</button>
            <button type="button" class="pillToggle" :class="{ active: grepCaseInsensitive }" :aria-pressed="grepCaseInsensitive" @click="grepCaseInsensitive = !grepCaseInsensitive">忽略大小写</button>
            <button
              v-if="!isAllScope"
              type="button"
              class="pillToggle"
              :class="{ active: grepNewestFirst }"
              :aria-pressed="grepNewestFirst"
              @click="grepNewestFirst = !grepNewestFirst"
            >
              {{ grepNewestFirst ? '最新在前' : '时间正序' }}
            </button>
            <button type="button" class="pillToggle" :class="{ active: grepWrap }" :aria-pressed="grepWrap" @click="grepWrap = !grepWrap">自动换行</button>
            <button type="button" class="pillToggle" :class="{ active: foldLongLines }" :aria-pressed="foldLongLines" @click="foldLongLines = !foldLongLines">长行折叠</button>
            <span v-if="grepRegexInvalid" class="filterWarning">正则无效</span>
            <label class="contextSelect">
              上下文 -C
              <select v-model.number="grepContextRows" aria-label="上下文行数">
                <option v-for="value in GREP_CONTEXT_OPTIONS" :key="value" :value="value">{{ value }}</option>
              </select>
            </label>
            <button type="button" class="refreshButton" :disabled="grepLoading" @click="refreshGrep">
              {{ grepLoading ? '加载中' : grepActionLabel }}
            </button>
          </div>
        </div>

        <div v-if="isAllScope" class="grepHintRow">
          <span>全部历史通过服务端索引检索；修改 grep 条件后按 Enter 或点击“检索”刷新结果。</span>
        </div>
      </div>

      <div v-if="grepError" class="singleErrorBanner">{{ grepError }}</div>

      <div class="terminalViewportWrap">
        <div ref="grepViewportRef" class="terminalViewport" :class="{ wrapLines: grepWrap }">
          <div v-if="grepLoading && !grepRows.length" class="terminalEmpty">
            <span class="loadingSpinner" aria-hidden="true" />
            <span>正在{{ isAllScope ? '检索全部历史' : '加载最近日志' }}…</span>
          </div>
          <template v-else-if="grepRows.length">
            <template v-for="row in grepRows" :key="row.key">
              <div v-if="row.gapBefore" class="grepGap">
                <span>⋯</span>
                <span v-if="row.gapLines > 0">省略 {{ row.gapLines }} 行</span>
              </div>
              <div
                class="terminalRow"
                :class="[{ contextRow: row.context, foldedRow: isRowFolded(row) }, row.level ? 'level-' + row.level : '']"
                @pointerdown="rememberRowPointer"
                @click="handleRowClick(row, $event)"
              >
                <span class="lineNumber">{{ row.lineNo }}</span>
                <div class="terminalRowMain">
                  <code><LogLineContent :content="row.content" :pattern="row.context ? null : grepIncludeRegex" /></code>
                  <button
                    v-if="isRowFoldable(row)"
                    type="button"
                    class="foldToggleInline"
                    @click.stop="toggleRowFold(row)"
                  >
                    {{ isRowFolded(row) ? `展开全文 (${row.content.length} 字符)` : '收起长行' }}
                  </button>
                  <div class="rowActions" @click.stop>
                    <button type="button" class="rowActionButton" title="查看上下文" @click="contextForRow(row)">上下文</button>
                    <button v-if="row.json" type="button" class="rowActionButton jsonAction" title="查看格式化 JSON" @click="openRowJson(row)">{ } JSON</button>
                    <button
                      v-if="row.traceId"
                      type="button"
                      class="tracePill"
                      :title="'用 TraceId 过滤: ' + row.traceId"
                      @click="fillRowTrace(row)"
                    >
                      Trace {{ shortTrace(row.traceId) }}
                    </button>
                    <button
                      type="button"
                      class="rowActionButton"
                      :class="{ done: copiedRowKey === row.key }"
                      @click="copyRow(row)"
                    >
                      {{ copiedRowKey === row.key ? '已复制' : '复制' }}
                    </button>
                  </div>
                </div>
              </div>
            </template>
            <div v-if="isAllScope && grepSearch?.hasNext" class="loadMoreRow">
              <button type="button" class="loadMoreButton" :disabled="grepSearchLoadingMore" @click="loadMoreGrep">
                {{ grepSearchLoadingMore ? '加载中…' : '加载更多' }}
              </button>
            </div>
          </template>
          <div v-else class="terminalEmpty">
            <template v-if="grepError">
              <span class="emptyGlyph">!</span>
              <span>加载失败，请检查后端接口或点击“{{ grepActionLabel }}”重试。</span>
            </template>
            <template v-else>
              <span class="emptyGlyph">∅</span>
              <span>没有匹配的日志行，调整 grep / grep -v 条件。</span>
            </template>
          </div>
        </div>
      </div>
    </template>
  </section>
</template>
