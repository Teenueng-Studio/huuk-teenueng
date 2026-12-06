<script setup lang="ts">
import { computed } from 'vue'
import type { Brand } from '@/mock/db'

const props = defineProps<{
  brand: Brand
  activeBrandBg: string
  customBgStyle: Record<string, string>
  logoSlots: Array<{ index: number; url: string }>
  paletteDraft: string[]
  moodboard: string[]
  logoLabels: Record<number, string>
  paletteSlots: readonly string[]
  paletteRoles: Record<string, string>
  paletteUsage: Record<string, string>
  readableOn: (hex: string) => string
  hexToRgb: (hex: string) => string
  brandInitials: (name: string) => string
}>()

const brandName = computed(() => (props.brand.channel.trim() || 'YOUR BRAND').toUpperCase())
const brandLine = computed(() => `${brandName.value} · SUMMER 2026`)
const voiceLine = computed(() => (props.brand.voice.trim() || 'ONE VOICE. EVERYWHERE.').toUpperCase())
const typeLine = computed(() => {
  const font = props.brand.fonts.find((font) => font.trim())
  return font ? `${font.toUpperCase()}.` : 'TYPE DOES THE TALKING.'
})
const closingLine = computed(() => (props.brand.slogan.trim() || 'MAKE IT LOUD.').toUpperCase())

const themeColors = ['#FF3D2E', '#0057FF', '#FFD400', '#111111', '#00B364']
const slides = computed(() => {
  const userColors = props.paletteDraft.map((color) => color.trim()).filter(Boolean)
  const colors = userColors.length ? userColors : themeColors
  const content = [
    { headline: brandName.value, extra: 'arrow' },
    { headline: 'SAY LESS. MEAN MORE.', extra: 'arrow' },
    { headline: voiceLine.value, extra: 'arrow' },
    { headline: typeLine.value, extra: 'stat' },
    { headline: closingLine.value, extra: 'arrow' },
  ]
  return content.map((item, index) => {
    const color = colors[index % colors.length]
    return { ...item, color, ink: props.readableOn(color) }
  })
})
</script>

<template>
  <div id="brand-guideline-pdf" class="billboard-deck" aria-hidden="true">
    <section
      v-for="(slide, index) in slides"
      :key="index"
      class="billboard-slide"
      :style="{ background: slide.color, color: slide.ink, '--billboard-ink': slide.ink }"
    >
      <div class="billboard-main">
        <h2 class="billboard-headline">{{ slide.headline }}</h2>
      </div>
      <p class="billboard-brand">{{ brandLine }}</p>
      <span v-if="slide.extra === 'arrow'" class="billboard-arrow" aria-hidden="true">→</span>
      <span v-else class="billboard-stat" aria-hidden="true">Aa</span>
    </section>
  </div>
</template>
