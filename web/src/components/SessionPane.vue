<script setup lang="ts">
// One session: its conversation above, the composer below (SessionPane.qml).
import { computed, nextTick, onMounted, provide, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import AlertBadge from './AlertBadge.vue'
import AnimatedIcon from './AnimatedIcon.vue'
import ChatView from './ChatView.vue'
import CircleButton from './CircleButton.vue'
import Composer from './Composer.vue'
import Flourish from './Flourish.vue'
import QueueStrip from './QueueStrip.vue'
import StatusLine from './StatusLine.vue'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { useComposerStore } from '../stores/composer.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { motion } from '../theme/generated/motion.ts'
import { ALERT_RING_REACH } from './sharedMetrics.ts'

const { t } = useI18n()
// `composerShown` is false for a tile that is not focused in split view: the input box folds away
// (draft and attachments kept), while the status line and the queue strip stay.
const props = withDefaults(defineProps<{ session: ChatSession; composerShown?: boolean }>(), {
  composerShown: true,
})
const EMPTY_REMOVING = new Set<string>()
const connection = useConnectionStore()
const composerStore = useComposerStore()
const composer = computed(() => composerStore.of(props.session.id))
provide(chatSessionKey, props.session)

const following = ref(true)
const bottomSeq = ref(0)
const chatView = useTemplateRef<InstanceType<typeof ChatView>>('chatView')
const composerBox = useTemplateRef<InstanceType<typeof Composer>>('composerBox')
onMounted(() => composerBox.value?.focus())

defineExpose({ focusComposer: () => composerBox.value?.focus() })

// The tile that gets the focus gets the caret too.
watch(
  () => props.composerShown,
  (shown) => {
    if (shown) composerBox.value?.focus()
  },
  { flush: 'post' },
)

// An error that arrived out of sight puts a badge on the jump button, until the button is gone.
// The badge stays while the button fades out, so it does not pop away first.
const alerting = ref(false)
const alertFlourish = useTemplateRef<InstanceType<typeof Flourish>>('alertFlourish')
const alertBadge = useTemplateRef<HTMLElement>('alertBadge')
let clearAlert: ReturnType<typeof setTimeout> | undefined

async function onErrorOutOfSight(): Promise<void> {
  clearTimeout(clearAlert)
  const wasAlerting = alerting.value
  alerting.value = true
  await nextTick()
  if (!alertBadge.value) return
  // A later error while the badge is shown springs it again.
  if (wasAlerting) alertFlourish.value?.play(alertBadge.value)
  else alertFlourish.value?.enter(alertBadge.value)
}

watch(following, (isFollowing) => {
  if (!isFollowing) return
  clearAlert = setTimeout(() => (alerting.value = false), motion.standard)
})

function jumpToLatest(): void {
  following.value = true
  void chatView.value?.jumpToLatest()
}
</script>

<template>
  <div class="pane" :data-pane="session.id">
    <div class="chat">
      <ChatView
        ref="chatView"
        v-model:following="following"
        :session="session"
        @error-out-of-sight="onErrorOutOfSight"
        @bottom-seq="bottomSeq = $event"
      />
      <p class="empty" :class="{ hidden: session.blocks.length > 0 }">{{ t('chat.empty') }}</p>
    </div>
    <div class="composer-area">
      <div class="column">
        <div class="jump" :class="{ shown: !following }">
          <CircleButton :label="t('chat.jumpToLatest')" @click="jumpToLatest">
            <AnimatedIcon name="arrow-down" :size="20" />
          </CircleButton>
          <span v-if="alerting" class="alert">
            <Flourish ref="alertFlourish" :ring-reach="ALERT_RING_REACH" />
            <span ref="alertBadge" class="alert-dot"><AlertBadge :size="12" /></span>
          </span>
        </div>
        <StatusLine
          :session="session"
          :current-seq="bottomSeq"
          @jump-to-seq="(seq) => chatView?.jumpToMessage(seq)"
        />
        <QueueStrip
          v-if="connection.readonly"
          :messages="session.queued"
          :removing="EMPTY_REMOVING"
          compact-bottom
        />
        <Composer
          v-else
          ref="composerBox"
          :session="session"
          :composer="composer"
          :folded="!composerShown"
          @submitted="jumpToLatest"
        />
      </div>
    </div>
  </div>
</template>

<style scoped>
.pane {
  display: flex;
  flex: 1;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  box-sizing: border-box;
}

.chat {
  position: relative;
  flex: 1;
  min-width: 0;
  min-height: 0;
  box-sizing: border-box;
}

.empty {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  margin: 0;
  color: var(--text-muted);
  font-size: 22px;
  pointer-events: none;
  transition: opacity var(--motion-standard) var(--motion-ease);
}

.empty.hidden {
  opacity: 0;
}

.composer-area {
  min-width: 0;
  box-sizing: border-box;
  padding: 0 var(--page-padding) var(--composer-bottom-margin);
}

.column {
  position: relative;
  width: 100%;
  max-width: var(--content-width);
  min-width: 0;
  box-sizing: border-box;
  margin: 0 auto;
}

/* Stacked above the send button, on its center line. */
.jump {
  --state-color: var(--danger);
  position: absolute;
  right: 7px; /* send button center: composer padding 8 + half its 32px, less half this 34px button */
  bottom: calc(100% + 12px);
  opacity: 0;
  visibility: hidden;
  translate: 0 10px;
  transition:
    opacity var(--motion-standard) var(--motion-ease),
    translate var(--motion-standard) var(--motion-ease),
    visibility 0s linear var(--motion-standard);
}

.jump.shown {
  opacity: 1;
  visibility: visible;
  translate: 0 0;
  transition-delay: 0s;
}

/* On the button's rim, at its upper right. The background-colored ring cuts it out of the button. */
.alert {
  position: absolute;
  left: 21px;
  top: -3px;
  width: 16px;
  height: 16px;
  pointer-events: none;
}

.alert-dot {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: 50%;
  background: var(--background);
}
</style>
