<script setup lang="ts">
// The user's message (UserBlock.qml). It opens a turn: every message but the first sits below a
// divider that separates it from the previous reply. Short messages hug their text.
import { computed, inject, onMounted, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { useTheme } from '../composables/useTheme.ts'
import { renderMarkdown } from '../markdown/markdown.ts'
import { cssEasing } from '../motion/cssEasing.ts'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'
import type { UserBlock } from '../model/blocks.ts'
import { splitImageTokens } from '../model/imageTokens.ts'
import { stripSessionEnvelope } from '../model/sessionEnvelope.ts'
import { useNoticesStore } from '../stores/notices.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import type { SessionJumpTarget } from '../stores/workspace.ts'
import { motion } from '../theme/generated/motion.ts'
import Chevron from './Chevron.vue'
import Icon from './Icon.vue'
import ImageThumbs from './ImageThumbs.vue'
import RichContent from './RichContent.vue'
import { USER_THUMBNAIL_HEIGHT } from './toolLimits.ts'

const props = defineProps<{ block: UserBlock; fresh: boolean }>()

const { t } = useI18n()
const { isDark } = useTheme()
const workspace = useWorkspaceStore()
const notices = useNoticesStore()
const currentSession = inject(chatSessionKey, undefined)
const divider = useTemplateRef<HTMLElement>('divider')
const isSessionMessage = computed(() => props.block.source === 'peer' || props.block.source === 'spawn')
const expanded = ref(false)
const opened = ref(false) // session message body is rendered on first unfold
watch(
  () => props.block.key,
  () => {
    expanded.value = false
    opened.value = false
  },
)
function toggle(): void {
  expanded.value = !expanded.value
  opened.value ||= expanded.value
}
const resolvedSenderId = computed(() =>
  props.block.senderId && workspace.hasSession(props.block.senderId) ? props.block.senderId : undefined,
)
watch(
  [
    isSessionMessage,
    () => props.block.senderId,
    () => workspace.historyLoaded,
    () => workspace.resolvedSessions,
  ],
  ([sessionMsg, senderId]) => {
    const trimmed = senderId?.trim()
    if (!sessionMsg || !trimmed) return
    if (!workspace.hasSession(trimmed)) workspace.ensureSessionResolved(trimmed)
  },
  { immediate: true },
)
function openSender(): void {
  const senderId = resolvedSenderId.value
  if (!senderId) return
  let target: SessionJumpTarget | undefined
  if (props.block.source === 'peer' && props.block.peerMessageId) {
    target = { toolMatch: { kind: 'peer_msg', needle: props.block.peerMessageId } }
  } else if (props.block.source === 'spawn' && currentSession?.id) {
    target = { toolMatch: { kind: 'spawn_child', needle: currentSession.id } }
  }
  const run = target ? workspace.openSession(senderId, target) : workspace.openSession(senderId)
  run.catch((error) => notices.pushError(error))
}
// Messages that are not what the user typed say where they come from.
const caption = computed(() => {
  const { source, senderName } = props.block
  if (source === 'peer')
    return { icon: 'chat-send-16', text: t('message.fromPeer', { name: senderName ?? '' }) } as const
  if (source === 'spawn')
    return { icon: 'chat-plus-16', text: t('message.createdBy', { name: senderName ?? '' }) } as const
  if (source === 'reminder') return { icon: 'retry-16', text: t('message.reminder') } as const
  if (source === 'shell') return { icon: 'terminal-16', text: t('message.shell') } as const
  return undefined
})
const displayBody = computed(() => stripSessionEnvelope(props.block.source, props.block.text))
const shellHtml = computed(() =>
  props.block.source === 'shell' ? renderMarkdown(props.block.text, isDark.value) : '',
)
const textSegments = computed(() =>
  props.block.source === 'shell' || isSessionMessage.value ? [] : splitImageTokens(props.block.text),
)
// Draws the divider across only for a freshly sent message.
onMounted(() => {
  if (!props.fresh || prefersReducedMotion()) return
  divider.value?.animate([{ scale: '0 1' }, { scale: '1 1' }], {
    duration: motion.slow,
    easing: cssEasing('--motion-ease'),
  })
})
</script>

<template>
  <div class="user" :class="[`source-${block.source}`, { later: block.opensTurn }]">
    <div v-if="block.opensTurn" ref="divider" class="divider" />
    <div class="bubble" :class="{ session: isSessionMessage }">
      <div v-if="isSessionMessage && caption" class="caption session-header" @click="toggle">
        <button
          v-if="resolvedSenderId"
          type="button"
          class="sender-link"
          :title="t('message.openSourceSession')"
          @click.stop="openSender"
        >
          <Icon :icon="caption.icon" />
          <span class="sender-text">{{ caption.text }}</span>
        </button>
        <span v-else class="sender-label">
          <Icon :icon="caption.icon" />
          <span class="sender-text">{{ caption.text }}</span>
        </span>
        <button
          type="button"
          class="fold-toggle"
          :aria-expanded="expanded"
          :aria-label="expanded ? t('message.collapse') : t('message.expand')"
          @click.stop="toggle"
        >
          <Chevron class="chevron" :class="{ open: expanded }" />
        </button>
      </div>
      <div v-else-if="caption" class="caption">
        <Icon :icon="caption.icon" />
        <span>{{ caption.text }}</span>
      </div>
      <div v-if="isSessionMessage" class="session-body" :class="{ open: expanded }">
        <div class="session-fold">
          <div v-if="opened" class="session-content">
            <RichContent
              :text="displayBody"
              :key-prefix="block.key"
              :message-id="block.messageId"
              :stale="block.stale"
            />
            <ImageThumbs
              v-if="block.images.length > 0"
              :images="block.images"
              :height="USER_THUMBNAIL_HEIGHT"
            />
          </div>
        </div>
      </div>
      <!-- eslint-disable-next-line vue/no-v-html -->
      <div v-else-if="shellHtml" class="text shell prose" v-html="shellHtml" />
      <div v-else class="text">
        <template v-for="(segment, index) in textSegments" :key="index">
          <span v-if="segment.isImageToken" class="image-token">{{ segment.text }}</span>
          <template v-else>{{ segment.text }}</template>
        </template>
      </div>
    </div>
    <ImageThumbs
      v-if="!isSessionMessage && block.images.length > 0"
      :images="block.images"
      :height="USER_THUMBNAIL_HEIGHT"
    />
  </div>
</template>

<style scoped>
.user {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: var(--turn-gap);
}

.user.later {
  padding-top: var(--turn-gap);
}

.divider {
  align-self: stretch;
  height: 1px;
  background: var(--border);
  transform-origin: left;
}

.bubble {
  --bar: transparent;
  max-width: 100%;
  padding: var(--user-block-vertical-padding) var(--user-block-horizontal-padding);
  border-radius: var(--radius-large);
  background: var(--user-bubble);
  box-shadow:
    inset 3px 0 0 var(--bar),
    inset 0 0 0 1px var(--user-bubble-border);
}

.text {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.image-token {
  color: var(--accent-text);
}
.caption {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 6px;
  color: var(--tone);
  font-size: var(--small-font-size);
  font-weight: bold;
}

.source-peer .bubble,
.source-spawn .bubble,
.source-reminder .bubble,
.source-shell .bubble {
  background: var(--surface);
  box-shadow: inset 3px 0 0 var(--bar);
}

.source-peer .bubble,
.source-spawn .bubble {
  --bar: var(--info);
  --tone: var(--info-text);
}

.bubble.session {
  width: 100%;
  min-width: 0;
}

.caption.session-header {
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 0;
  cursor: pointer;
  user-select: none;
}

.sender-link,
.sender-label {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  color: inherit;
  text-align: left;
}

.sender-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sender-link:hover .sender-text {
  text-decoration: underline;
  text-underline-offset: 2px;
}

.fold-toggle {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  margin: -4px -4px -4px 0;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  transition: color var(--motion-quick) var(--motion-ease);
}

.fold-toggle:hover {
  color: var(--tone);
}

.chevron {
  transition: rotate var(--motion-standard) var(--motion-ease);
}

.chevron.open {
  rotate: 90deg;
}

.session-body {
  display: grid;
  grid-template-rows: 0fr;
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.session-body.open {
  grid-template-rows: 1fr;
}

.session-fold {
  min-height: 0;
  overflow: hidden;
}

.session-content {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 8px;
  min-width: 0;
}

.source-reminder .bubble,
.source-shell .bubble {
  --bar: var(--warning);
  --tone: var(--warning-text);
}

.source-shell .bubble {
  background: var(--code-background);
}

.shell {
  font: var(--code-font-size) / 1.45 var(--font-mono);
  white-space: normal;
}
</style>
