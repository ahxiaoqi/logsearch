<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { copyText } from '../clipboard'
import { detectLogLevel, extractJsonSnippet, type JsonSnippet, type LogLevel } from '../domain/logFormat'
import type { AroundResponse, ContextLine, PreviewMode, SearchHit } from '../domain/logs'
import LogLineContent from './LogLineContent.vue'

type DecoratedLine = {
  line: ContextLine
  level: LogLevel | null
  json: JsonSnippet | null
}

const props = defineProps<{
  selectedHit: SearchHit
  expanded: boolean
  previewLines: ContextLine[]
  previewMode: PreviewMode
  expandRows: number
  aroundLoading: boolean
  around: AroundResponse | null
  highlightRegex: RegExp | null
}>()

const emit = defineEmits<{
  close: []
  toggleExpanded: []
  loadInitial: []
  updateExpandRows: [value: number]
  expandBefore: []
  expandAfter: []
  expandBoth: []
  openJson: [payload: { title: string; raw: string; formatted: string }]
}>()

const EXPAND_OPTIONS = [20, 50, 100, 200]
const copiedLineNo = ref<number | null>(null)
let copiedTimer: number | null = null

const decoratedLines = computed<DecoratedLine[]>(() => props.previewLines.map((line) => ({
  line,
  level: detectLogLevel(line.content),
  json: extractJsonSnippet(line.content),
})))

async function copyLine(row: DecoratedLine) {
  const ok = await copyText(row.line.content)
  if (!ok) return
  copiedLineNo.value = row.line.lineNo
  if (copiedTimer !== null) window.clearTimeout(copiedTimer)
  copiedTimer = window.setTimeout(() => {
    copiedLineNo.value = null
    copiedTimer = null
  }, 1400)
}

function openJsonForRow(row: DecoratedLine) {
  if (!row.json) return
  emit('openJson', {
    title: `${props.selectedHit.path} · 第 ${row.line.lineNo} 行`,
    raw: row.json.raw,
    formatted: row.json.formatted,
  })
}

onBeforeUnmount(() => {
  if (copiedTimer !== null) window.clearTimeout(copiedTimer)
})
</script>

<template>
  <div class="previewHeader">
    <div class="previewTitle">
      <span class="previewPath" :title="selectedHit.path">{{ selectedHit.path }}</span>
    </div>
    <div class="previewActions">
      <strong>第 {{ selectedHit.lineNo }} 行</strong>
      <label class="previewInlineSelect">
        每次
        <select :value="expandRows" @change="emit('updateExpandRows', Number(($event.target as HTMLSelectElement).value))">
          <option v-for="value in EXPAND_OPTIONS" :key="value" :value="value">
            {{ value }}
          </option>
        </select>
        行
      </label>
      <button
        type="button"
        class="contextButton"
        :disabled="aroundLoading || (previewMode === 'around' && !around?.hasBefore)"
        @click="previewMode === 'around' ? emit('expandBefore') : emit('loadInitial')"
      >
        向上
      </button>
      <button
        type="button"
        class="contextButton"
        :disabled="aroundLoading || (previewMode === 'around' && !around?.hasAfter)"
        @click="previewMode === 'around' ? emit('expandAfter') : emit('loadInitial')"
      >
        向下
      </button>
      <button type="button" class="contextButton primary" :disabled="aroundLoading" @click="previewMode === 'around' ? emit('expandBoth') : emit('loadInitial')">
        上下
      </button>
      <button class="previewActionButton" type="button" @click="emit('toggleExpanded')">
        {{ expanded ? '退出全屏' : '全屏' }}
      </button>
      <button class="previewClose" type="button" aria-label="关闭预览" title="关闭预览" @click="emit('close')">x</button>
    </div>
  </div>
  <div class="logViewport">
    <div
      v-for="row in decoratedLines"
      :key="row.line.lineNo"
      class="logLine"
      :class="[{ matchLine: row.line.lineNo === selectedHit.lineNo }, row.level ? 'level-' + row.level : '']"
    >
      <span class="lineNumber">{{ row.line.lineNo }}</span>
      <code><LogLineContent :content="row.line.content" :pattern="highlightRegex" /></code>
      <div class="rowActions logLineActions" @click.stop>
        <button
          v-if="row.json"
          type="button"
          class="rowActionButton jsonAction"
          title="查看格式化 JSON"
          @click="openJsonForRow(row)"
        >
          { } JSON
        </button>
        <button
          type="button"
          class="rowActionButton"
          :class="{ done: copiedLineNo === row.line.lineNo }"
          @click="copyLine(row)"
        >
          {{ copiedLineNo === row.line.lineNo ? '已复制' : '复制' }}
        </button>
      </div>
    </div>
  </div>
</template>
