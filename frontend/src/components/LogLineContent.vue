<script setup lang="ts">
import { computed } from 'vue'
import { findLogLevelToken, type LogLevel } from '../domain/logFormat'

type RenderPart = {
  text: string
  match: boolean
  level: LogLevel | null
}

const props = withDefaults(defineProps<{
  content: string
  pattern?: RegExp | null
}>(), {
  pattern: null,
})

function collectMatchSpans(content: string, pattern: RegExp | null) {
  if (!pattern) return []
  const safePattern = pattern.global ? pattern : new RegExp(pattern.source, `${pattern.flags}g`)
  safePattern.lastIndex = 0
  const spans: Array<{ start: number; end: number }> = []
  for (const match of content.matchAll(safePattern)) {
    if (!match[0]) continue
    const start = match.index ?? 0
    spans.push({ start, end: start + match[0].length })
  }
  return spans
}

const parts = computed<RenderPart[]>(() => {
  const content = props.content
  if (!content) return []

  const token = findLogLevelToken(content)
  const spans = collectMatchSpans(content, props.pattern)
  const boundaries = new Set<number>([0, content.length])
  for (const span of spans) {
    boundaries.add(span.start)
    boundaries.add(span.end)
  }
  if (token) {
    boundaries.add(token.index)
    boundaries.add(token.index + token.length)
  }

  const points = [...boundaries].sort((left, right) => left - right)
  const result: RenderPart[] = []

  for (let index = 0; index < points.length - 1; index += 1) {
    const start = points[index]
    const end = points[index + 1]
    if (start >= end) continue

    const match = spans.some((span) => start >= span.start && end <= span.end)
    const level = token && start >= token.index && end <= token.index + token.length ? token.level : null
    const previous = result[result.length - 1]
    if (previous && previous.match === match && previous.level === level) {
      previous.text += content.slice(start, end)
    } else {
      result.push({ text: content.slice(start, end), match, level })
    }
  }

  return result
})
</script>

<template>
  <template v-for="(part, index) in parts" :key="index">
    <mark v-if="part.match">
      <span v-if="part.level" class="logLevelToken" :class="'level-' + part.level">{{ part.text }}</span>
      <template v-else>{{ part.text }}</template>
    </mark>
    <span v-else-if="part.level" class="logLevelToken" :class="'level-' + part.level">{{ part.text }}</span>
    <template v-else>{{ part.text }}</template>
  </template>
</template>
