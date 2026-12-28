<script setup lang="ts">
// A labeled configuration form row supporting horizontal (compact control) and vertical (wide/tall
// editor) layouts, optional description hint, validation error, and a Reset action.
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useEditHost } from '../../config/subscriptionEdits.ts'
import TextButton from '../TextButton.vue'

const props = withDefaults(
  defineProps<{
    label: string
    description?: string
    vertical?: boolean
    forId?: string
    canReset?: boolean
    resetLabel?: string
    subscriptionPaths?: string[][]
    wholeField?: boolean
    error?: string
  }>(),
  {
    description: undefined,
    vertical: false,
    forId: undefined,
    canReset: false,
    resetLabel: undefined,
    subscriptionPaths: () => [],
    wholeField: false,
    error: undefined,
  },
)

const emit = defineEmits<{ reset: [] }>()
const { t } = useI18n()
const host = useEditHost()
const subscribed = computed(() => host?.subscribed() === true)
const target = computed(() => (subscribed.value ? host?.target(props.subscriptionPaths) : undefined))
const showReset = computed(() => (subscribed.value ? !!target.value : props.canReset))
const heading = computed(() =>
  target.value ? `${props.label} · ${t('config.editor.subscription.modified')}` : props.label,
)
const action = computed(() => {
  if (!subscribed.value) return props.resetLabel ?? t('config.reset')
  return props.wholeField ? t('config.editor.subscription.resetField') : t('config.reset')
})

function reset(): void {
  if (!subscribed.value) emit('reset')
  else if (target.value) host?.request(target.value)
}
</script>

<template>
  <div class="form-row" :class="{ vertical }">
    <div class="meta">
      <div class="heading">
        <label v-if="forId" class="label" :for="forId">{{ heading }}</label>
        <span v-else class="label">{{ heading }}</span>
        <div v-if="showReset || $slots.actions" class="actions">
          <slot name="actions" />
          <TextButton v-if="showReset" :label="action" @click="reset" />
        </div>
      </div>
      <p v-if="description" class="description">{{ description }}</p>
    </div>

    <div class="control">
      <slot />
      <p v-if="error" class="error" role="alert">{{ error }}</p>
    </div>
  </div>
</template>

<style scoped>
.form-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 10px 0;
}

.form-row.vertical {
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
}

.meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}

.heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 4px 8px;
}

.label {
  min-width: 0;
  color: var(--text);
  font-size: var(--font-size);
  font-weight: 500;
}

.actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
}

.actions :deep(.text-button) {
  flex: none;
}

.actions :deep(.text-button .face) {
  white-space: nowrap;
}

.description {
  margin: 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  line-height: 1.4;
}

.control {
  flex: none;
  min-width: 220px;
  max-width: 100%;
}

.vertical .control {
  width: 100%;
  min-width: 0;
}

.error {
  margin: 4px 0 0;
  color: var(--danger-text);
  font-size: var(--small-font-size);
}

@media (max-width: 600px) {
  .form-row {
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
  }

  .control {
    width: 100%;
    min-width: 0;
  }
}
</style>
