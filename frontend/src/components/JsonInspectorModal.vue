<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { copyText } from '../clipboard'

type JsonToken = {
  text: string
  kind: string
}

const props = defineProps<{
  title: string
  raw: string
  formatted: string
}>()

const emit = defineEmits<{
  close: []
}>()

const showRaw = ref(false)
const copied = ref(false)
let copyTimer: number | null = null

const JSON_TOKEN_PATTERN = /("(?:\\.|[^"\\])*")|(-?\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b)|\b(true|false)\b|\b(null)\b|([{}[\],:])|(\s+)|([\s\S])/g

function tokenizeJson(text: string): JsonToken[] {
  const tokens: JsonToken[] = []
  JSON_TOKEN_PATTERN.lastIndex = 0

  for (const match of text.matchAll(JSON_TOKEN_PATTERN)) {
    const value = match[0]
    const index = match.index ?? 0

    if (match[1]) {
      const rest = text.slice(index + value.length)
      const kind = /^\s*:/.test(rest) ? 'jsonKey' : 'jsonString'
      tokens.push({ text: value, kind })
    } else if (match[2]) {
      tokens.push({ text: value, kind: 'jsonNumber' })
    } else if (match[3]) {
      tokens.push({ text: value, kind: 'jsonBoolean' })
    } else if (match[4]) {
      tokens.push({ text: value, kind: 'jsonNull' })
    } else if (match[5]) {
      tokens.push({ text: value, kind: 'jsonPunct' })
    } else if (match[6]) {
      tokens.push({ text: value, kind: 'jsonSpace' })
    } else {
      tokens.push({ text: value, kind: 'jsonPlain' })
    }
  }

  return tokens
}

const jsonTokens = computed(() => tokenizeJson(props.formatted))

async function copyJson() {
  const ok = await copyText(props.formatted)
  if (!ok) return
  copied.value = true
  if (copyTimer !== null) window.clearTimeout(copyTimer)
  copyTimer = window.setTimeout(() => {
    copied.value = false
    copyTimer = null
  }, 1600)
}

function handleEscape(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    event.preventDefault()
    emit('close')
  }
}

onMounted(() => {
  window.addEventListener('keydown', handleEscape)
})

onBeforeUnmount(() => {
  window.removeEventListener('keydown', handleEscape)
  if (copyTimer !== null) window.clearTimeout(copyTimer)
})
</script>

<template>
  <div class="jsonModalOverlay" role="dialog" aria-modal="true" :aria-label="title" @click.self="emit('close')">
    <section class="jsonModal">
      <header class="jsonModalHeader">
        <div class="jsonModalTitle">
          <span class="jsonModalBadge">{ }</span>
          <div class="jsonModalTitleText">
            <strong>JSON 检查器</strong>
            <span :title="title">{{ title }}</span>
          </div>
        </div>
        <div class="jsonModalActions">
          <div class="jsonViewSwitch" role="group" aria-label="JSON 显示模式">
            <span class="jsonViewIndicator" :style="{ transform: showRaw ? 'translateX(100%)' : 'translateX(0)' }" aria-hidden="true" />
            <button type="button" :class="{ active: !showRaw }" :aria-pressed="!showRaw" @click="showRaw = false">格式化</button>
            <button type="button" :class="{ active: showRaw }" :aria-pressed="showRaw" @click="showRaw = true">原始行</button>
          </div>
          <button type="button" class="jsonCopyButton" :class="{ copied }" @click="copyJson">
            {{ copied ? '已复制' : '复制 JSON' }}
          </button>
          <button type="button" class="previewClose" aria-label="关闭 JSON 检查器" title="关闭" @click="emit('close')">×</button>
        </div>
      </header>
      <div class="jsonModalBody">
        <pre v-if="showRaw" class="jsonRaw"><code>{{ raw }}</code></pre>
        <pre v-else class="jsonCode"><code><span
          v-for="(token, index) in jsonTokens"
          :key="index"
          :class="token.kind"
        >{{ token.text }}</span></code></pre>
      </div>
    </section>
  </div>
</template>
