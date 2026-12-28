pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Visual editor section 1: Top-level General settings ($name, model, small_model, default_agent,
// compaction, retry, images, tui defaults, enabled_providers, disabled_providers).
Column {
	id: section
	objectName: "configGeneralSection"

	required property ConfigEditorController editor
	property bool mutating: false
	property var modelOpts: []
	property var agentOpts: []
	property var modelVariantOpts: []
	property var smallModelVariantOpts: []
	property string customProxyDraft: ""
	property bool editingCustomProxy: false
	readonly property string effectiveProxyMode: {
		if (editor.revision < 0)
			return "system"
		if (editingCustomProxy)
			return "custom"
		return proxyModeFromValue(editor.valueAt(["proxy"]))
	}

	readonly property bool hasValidationError: compactionRecommendField.hasValidationError
		|| compactionThresholdField.hasValidationError
		|| retryMaxDelayField.hasValidationError
	readonly property bool hasPendingChanges: compactionRecommendField.hasUncommittedEdit
		|| compactionThresholdField.hasUncommittedEdit
		|| retryMaxDelayField.hasUncommittedEdit
		|| enabledProvidersEditor.hasUncommittedEdit
		|| disabledProvidersEditor.hasUncommittedEdit

	function mutate(fn) {
		mutating = true
		fn()
		mutating = false
	}

	function strAt(path) {
		const v = editor.valueAt(path)
		return typeof v === "string" ? v : ""
	}

	function numAt(path) {
		const v = editor.valueAt(path)
		return typeof v === "number" && Number.isFinite(v) ? v : undefined
	}

	function boolAt(path, fallback) {
		return editor.boolAt(path, fallback)
	}

	function listAt(path) {
		const v = editor.valueAt(path)
		return Fields.isArray(v) ? Fields.toArray(v).map(item => String(item ?? "")) : []
	}

	function resetPath(path) {
		section.forceActiveFocus()
		editor.removeAt(path)
	}

	function proxyModeFromValue(v) {
		if (v === undefined || v === null)
			return "system"
		if (v === false)
			return "none"
		if (typeof v === "string") {
			const trimmed = v.trim()
			const lower = trimmed.toLowerCase()
			if (trimmed === "" || lower === "system")
				return "system"
			if (lower === "none" || lower === "direct")
				return "none"
			return "custom"
		}
		return "system"
	}

	function isSupportedProxyUrl(trimmed) {
		return /^(?:https?|socks5h?|socks4a?):\/\//i.test(trimmed) || /\{env:\s*[^}\s]+\s*\}/.test(trimmed)
	}

	function proxyUrlError(raw) {
		const trimmed = String(raw ?? "").trim()
		if (trimmed === "" || isSupportedProxyUrl(trimmed))
			return ""
		return qsTr("Unsupported proxy URL. Use http://, https://, socks5://, socks5h://, socks4://, socks4a://, or {env:VAR}.")
	}

	function splitModelRef(raw) {
		const trimmed = String(raw ?? "").trim()
		if (trimmed === "")
			return { base: "", variant: "" }
		const hash = trimmed.lastIndexOf("#")
		if (hash < 0)
			return { base: trimmed, variant: "" }
		return {
			base: trimmed.slice(0, hash).trim(),
			variant: trimmed.slice(hash + 1).trim()
		}
	}

	function refreshModelVariantOptions() {
		const base = modelSelect.value.trim()
		modelVariantOpts = base !== "" ? editor.variantOptions(base) : []
	}

	function setDefaultModel(raw) {
		const trimmed = String(raw ?? "").trim()
		if (trimmed === "") {
			mutate(() => editor.removeAt(["model"]))
			modelSelect.value = ""
			modelVariantSelect.value = ""
			refreshModelVariantOptions()
			return
		}
		if (trimmed.indexOf("#") >= 0) {
			const parts = splitModelRef(trimmed)
			if (parts.base === "") {
				mutate(() => editor.removeAt(["model"]))
				modelSelect.value = ""
				modelVariantSelect.value = ""
				refreshModelVariantOptions()
				return
			}
			const value = parts.variant !== "" ? (parts.base + "#" + parts.variant) : parts.base
			mutate(() => editor.setStringAt(["model"], value))
			modelSelect.value = parts.base
			modelVariantSelect.value = parts.variant
			refreshModelVariantOptions()
			return
		}
		const current = splitModelRef(strAt(["model"]))
		let keepVariant = ""
		if (current.variant !== "") {
			if (current.base === trimmed) {
				keepVariant = current.variant
			} else {
				const opts = editor.variantOptions(trimmed)
				for (let i = 0; i < opts.length; ++i) {
					const v = typeof opts[i] === "string" ? opts[i] : String(opts[i].value ?? "")
					if (v === current.variant) {
						keepVariant = current.variant
						break
					}
				}
			}
		}
		const value = keepVariant !== "" ? (trimmed + "#" + keepVariant) : trimmed
		mutate(() => editor.setStringAt(["model"], value))
		modelSelect.value = trimmed
		modelVariantSelect.value = keepVariant
		refreshModelVariantOptions()
	}

	function setDefaultModelVariant(raw) {
		const base = modelSelect.value.trim()
		if (base === "")
			return
		const variant = String(raw ?? "").trim()
		const value = variant !== "" ? (base + "#" + variant) : base
		mutate(() => editor.setStringAt(["model"], value))
		modelVariantSelect.value = variant
	}

	function refreshSmallModelVariantOptions() {
		const base = smallModelSelect.value.trim()
		smallModelVariantOpts = base !== "" ? editor.variantOptions(base) : []
	}

	function setSmallModel(raw) {
		const trimmed = String(raw ?? "").trim()
		if (trimmed === "") {
			mutate(() => editor.removeAt(["small_model"]))
			smallModelSelect.value = ""
			smallModelVariantSelect.value = ""
			refreshSmallModelVariantOptions()
			return
		}
		if (trimmed.indexOf("#") >= 0) {
			const parts = splitModelRef(trimmed)
			if (parts.base === "") {
				mutate(() => editor.removeAt(["small_model"]))
				smallModelSelect.value = ""
				smallModelVariantSelect.value = ""
				refreshSmallModelVariantOptions()
				return
			}
			const value = parts.variant !== "" ? (parts.base + "#" + parts.variant) : parts.base
			mutate(() => editor.setStringAt(["small_model"], value))
			smallModelSelect.value = parts.base
			smallModelVariantSelect.value = parts.variant
			refreshSmallModelVariantOptions()
			return
		}
		const current = splitModelRef(strAt(["small_model"]))
		const keepVariant = current.base === trimmed ? current.variant : ""
		const value = keepVariant !== "" ? (trimmed + "#" + keepVariant) : trimmed
		mutate(() => editor.setStringAt(["small_model"], value))
		smallModelSelect.value = trimmed
		smallModelVariantSelect.value = keepVariant
		refreshSmallModelVariantOptions()
	}

	function setSmallModelVariant(raw) {
		const base = smallModelSelect.value.trim()
		if (base === "")
			return
		const variant = String(raw ?? "").trim()
		const value = variant !== "" ? (base + "#" + variant) : base
		mutate(() => editor.setStringAt(["small_model"], value))
		smallModelVariantSelect.value = variant
	}

	function syncControls() {
		modelOpts = editor.modelOptions()
		agentOpts = editor.agentOptions()
		nameField.text = strAt(["$name"])
		const modelParts = splitModelRef(strAt(["model"]))
		modelSelect.value = modelParts.base
		modelVariantSelect.value = modelParts.variant
		refreshModelVariantOptions()
		const smallParts = splitModelRef(strAt(["small_model"]))
		smallModelSelect.value = smallParts.base
		smallModelVariantSelect.value = smallParts.variant
		refreshSmallModelVariantOptions()
		defaultAgentSelect.value = strAt(["default_agent"])
		compactionRecommendField.value = numAt(["compaction", "recommend"])
		compactionThresholdField.value = numAt(["compaction", "threshold"])
		retryMaxDelayField.value = numAt(["retry", "max_delay"])
		enabledProvidersEditor.values = listAt(["enabled_providers"])
		disabledProvidersEditor.values = listAt(["disabled_providers"])
		const proxyVal = editor.valueAt(["proxy"])
		const proxyMode = proxyModeFromValue(proxyVal)
		if (proxyMode === "custom") {
			const proxyStr = typeof proxyVal === "string" ? proxyVal : ""
			editingCustomProxy = false
			customProxyDraft = proxyStr
			generalProxyUrlField.text = proxyStr
			generalProxyModeSelect.value = "custom"
		} else if (editingCustomProxy) {
			generalProxyModeSelect.value = "custom"
		} else {
			customProxyDraft = ""
			generalProxyUrlField.text = ""
			generalProxyModeSelect.value = proxyMode
		}
		const rawUpdateCheck = strAt(["update", "check"]).trim().toLowerCase()
		updateCheckSelect.value = (rawUpdateCheck === "manual" || rawUpdateCheck === "off") ? rawUpdateCheck : "startup"
	}

	function commitPending() {
		const trimmedName = nameField.text.trim()
		if (nameField.text !== trimmedName) {
			nameField.text = trimmedName
			mutate(() => editor.setStringAt(["$name"], trimmedName))
		}
		const trimmedProxy = generalProxyUrlField.text.trim()
		if (generalProxyUrlField.text !== trimmedProxy) {
			generalProxyUrlField.text = trimmedProxy
			customProxyDraft = trimmedProxy
			mutate(() => {
				if (trimmedProxy === "")
					editor.removeAt(["proxy"])
				else
					editor.setValueAt(["proxy"], trimmedProxy)
			})
		}
		const okEnabled = enabledProvidersEditor.commitPending()
		const okDisabled = disabledProvidersEditor.commitPending()
		return okEnabled && okDisabled && !hasValidationError
	}

	function resetSubEditors() {
		compactionRecommendField.resetState()
		compactionThresholdField.resetState()
		retryMaxDelayField.resetState()
		editingCustomProxy = false
		customProxyDraft = ""
		generalProxyUrlField.text = ""
		enabledProvidersEditor.resetState()
		disabledProvidersEditor.resetState()
		syncControls()
	}

	width: parent ? parent.width : 560
	spacing: 4

	Component.onCompleted: syncControls()

	Connections {
		target: section.editor
		function onParsedChanged() {
			if (!section.mutating) {
				section.syncControls()
			} else {
				section.modelOpts = section.editor.modelOptions()
				section.agentOpts = section.editor.agentOptions()
				section.refreshModelVariantOptions()
				section.refreshSmallModelVariantOptions()
			}
		}
	}

	Connections {
		target: Workspace.config
		function onChanged() {
			section.modelOpts = section.editor.modelOptions()
			section.agentOpts = section.editor.agentOptions()
			section.refreshModelVariantOptions()
			section.refreshSmallModelVariantOptions()
		}
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		bottomPadding: 4
		text: qsTr("Profile & Defaults")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["$name"]]
		label: qsTr("Profile label")
		badge: "$name"
		description: qsTr("Friendly name shown in the profile switcher; ignored by the runtime.")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["$name"])
		onResetClicked: section.resetPath(["$name"])

		DialogField {
			id: nameField
			objectName: "generalProfileNameField"
			width: parent.width
			placeholderText: qsTr("e.g. Work Anthropic, Local Ollama")
			onEdited: section.mutate(() => section.editor.setStringAt(["$name"], text.trim() === "" ? "" : text))
			onEditingFinished: {
				const trimmed = text.trim()
				if (text !== trimmed)
					text = trimmed
				section.mutate(() => section.editor.setStringAt(["$name"], trimmed))
			}
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["model"]]
		objectName: "generalModelRow"
		label: qsTr("Default model")
		badge: "model"
		description: qsTr("Model for agents that do not specify one (provider/model).")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["model"])
		onResetClicked: section.resetPath(["model"])

		SelectField {
			id: modelSelect
			objectName: "generalModelSelect"
			width: parent.width
			editable: true
			clearable: true
			options: section.modelOpts
			placeholderText: qsTr("provider/model")
			onValueChanged: section.refreshModelVariantOptions()
			onActivated: val => section.setDefaultModel(val)
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["model"]]
		wholeModel: true
		objectName: "generalModelVariantRow"
		label: qsTr("Default model variant")
		badge: "model#variant"
		description: qsTr("Optional thinking effort / variant for the default model.")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.splitModelRef(section.strAt(["model"])).variant !== ""
		onResetClicked: section.setDefaultModelVariant("")

		SelectField {
			id: modelVariantSelect
			objectName: "generalModelVariantSelect"
			width: parent.width
			enabled: modelSelect.value.trim() !== ""
			editable: true
			clearable: true
			options: section.modelVariantOpts
			placeholderText: qsTr("None")
			onActivated: val => section.setDefaultModelVariant(val)
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["small_model"]]
		label: qsTr("Small model")
		badge: "small_model"
		description: qsTr("Lightweight model used to generate session titles.")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["small_model"])
		onResetClicked: section.resetPath(["small_model"])

		SelectField {
			id: smallModelSelect
			objectName: "generalSmallModelSelect"
			width: parent.width
			editable: true
			clearable: true
			options: section.modelOpts
			placeholderText: qsTr("Same as session model")
			onValueChanged: section.refreshSmallModelVariantOptions()
			onActivated: val => section.setSmallModel(val)
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["small_model"]]
		wholeModel: true
		label: qsTr("Small model variant")
		badge: "small_model#variant"
		description: qsTr("Optional thinking effort / variant for title generation.")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.splitModelRef(section.strAt(["small_model"])).variant !== ""
		onResetClicked: section.setSmallModelVariant("")

		SelectField {
			id: smallModelVariantSelect
			objectName: "generalSmallModelVariantSelect"
			width: parent.width
			enabled: smallModelSelect.value.trim() !== ""
			editable: true
			clearable: true
			options: section.smallModelVariantOpts
			placeholderText: qsTr("None")
			onActivated: val => section.setSmallModelVariant(val)
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["default_agent"]]
		label: qsTr("Default agent")
		badge: "default_agent"
		description: qsTr("Agent selected when starting a new session.")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["default_agent"])
		onResetClicked: section.resetPath(["default_agent"])

		SelectField {
			id: defaultAgentSelect
			objectName: "generalDefaultAgentSelect"
			width: parent.width
			editable: true
			clearable: true
			options: section.agentOpts
			placeholderText: "build"
			onActivated: val => section.mutate(() => section.editor.setStringAt(["default_agent"], val))
		}
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		topPadding: 14
		bottomPadding: 4
		text: qsTr("Context Compaction")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["compaction", "auto"]]
		label: qsTr("Automatic compaction")
		badge: "compaction.auto"
		description: qsTr("Automatically summarize older turns when context reaches the threshold.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["compaction", "auto"])
		onResetClicked: section.resetPath(["compaction", "auto"])

		Switch {
			objectName: "compactionAutoSwitch"
			accessibleName: qsTr("Automatic compaction")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["compaction", "auto"], true)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["compaction", "auto"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["compaction", "recommend"]]
		label: qsTr("Recommended point")
		badge: "compaction.recommend"
		description: qsTr("Fraction (≤ 1, default 0.6) or token count (> 1) advised to the model.")
		controlWidth: 200
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["compaction", "recommend"])
		onResetClicked: { section.resetPath(["compaction", "recommend"]); compactionRecommendField.resetState() }

		NumberField {
			id: compactionRecommendField
			objectName: "compactionRecommendField"
			width: parent.width
			decimals: true
			minimum: 0
			exclusiveMinimum: true
			step: 0.05
			placeholderText: "0.6"
			onValueModified: val => section.mutate(() => section.editor.setValueAt(["compaction", "recommend"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["compaction", "threshold"]]
		label: qsTr("Automatic threshold")
		badge: "compaction.threshold"
		description: qsTr("Fraction (≤ 1, default 0.9) or token count (> 1) that triggers compaction.")
		controlWidth: 200
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["compaction", "threshold"])
		onResetClicked: { section.resetPath(["compaction", "threshold"]); compactionThresholdField.resetState() }

		NumberField {
			id: compactionThresholdField
			objectName: "compactionThresholdField"
			width: parent.width
			decimals: true
			minimum: 0
			exclusiveMinimum: true
			step: 0.05
			placeholderText: "0.9"
			onValueModified: val => section.mutate(() => section.editor.setValueAt(["compaction", "threshold"], val))
		}
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		topPadding: 14
		bottomPadding: 4
		text: qsTr("Retries, Images & TUI Defaults")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["retry", "max_delay"]]
		label: qsTr("Maximum retry backoff")
		badge: "retry.max_delay"
		description: qsTr("Cap in seconds for exponential backoff when retrying failed LLM requests.")
		controlWidth: 200
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["retry", "max_delay"])
		onResetClicked: { section.resetPath(["retry", "max_delay"]); retryMaxDelayField.resetState() }

		NumberField {
			id: retryMaxDelayField
			objectName: "retryMaxDelayField"
			width: parent.width
			minimum: 0
			step: 10
			suffix: "s"
			placeholderText: "600"
			onValueModified: val => section.mutate(() => section.editor.setValueAt(["retry", "max_delay"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["retry", "respect_headers"]]
		label: qsTr("Respect retry response headers")
		badge: "retry.respect_headers"
		description: qsTr("Honor Retry-After and rate-limit reset headers from upstream responses (highest precedence).")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["retry", "respect_headers"])
		onResetClicked: section.resetPath(["retry", "respect_headers"])

		Switch {
			objectName: "retryRespectHeadersSwitch"
			accessibleName: qsTr("Respect retry response headers")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["retry", "respect_headers"], true)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["retry", "respect_headers"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["retry", "respect_body_fields"]]
		label: qsTr("Respect retry body fields")
		badge: "retry.respect_body_fields"
		description: qsTr("Honor structured retry_after and retryDelay fields in JSON or SSE error payloads.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["retry", "respect_body_fields"])
		onResetClicked: section.resetPath(["retry", "respect_body_fields"])

		Switch {
			objectName: "retryRespectBodyFieldsSwitch"
			accessibleName: qsTr("Respect retry body fields")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["retry", "respect_body_fields"], true)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["retry", "respect_body_fields"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["retry", "parse_error_text"]]
		label: qsTr("Parse retry hints from error text")
		badge: "retry.parse_error_text"
		description: qsTr("Extract retry wait durations from free-form error messages when no higher-precedence hint is present.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["retry", "parse_error_text"])
		onResetClicked: section.resetPath(["retry", "parse_error_text"])

		Switch {
			objectName: "retryParseErrorTextSwitch"
			accessibleName: qsTr("Parse retry hints from error text")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["retry", "parse_error_text"], true)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["retry", "parse_error_text"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["images", "auto_resize"]]
		label: qsTr("Auto-resize images")
		badge: "images.auto_resize"
		description: qsTr("Downscale and recompress read, fetched, and pasted images for models.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["images", "auto_resize"])
		onResetClicked: section.resetPath(["images", "auto_resize"])

		Switch {
			accessibleName: qsTr("Auto-resize images")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["images", "auto_resize"], true)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["images", "auto_resize"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["tui", "sidebar"]]
		label: qsTr("Show sidebar by default")
		badge: "tui.sidebar"
		description: qsTr("Initial sidebar visibility in TUI sessions.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["tui", "sidebar"])
		onResetClicked: section.resetPath(["tui", "sidebar"])

		Switch {
			accessibleName: qsTr("Show sidebar by default")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["tui", "sidebar"], true)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["tui", "sidebar"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["tui", "thinking"]]
		label: qsTr("Expand thinking by default")
		badge: "tui.thinking"
		description: qsTr("Expand reasoning blocks initially in new sessions.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["tui", "thinking"])
		onResetClicked: section.resetPath(["tui", "thinking"])

		Switch {
			accessibleName: qsTr("Expand thinking by default")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["tui", "thinking"], false)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["tui", "thinking"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["tui", "details"]]
		label: qsTr("Expand tool details by default")
		badge: "tui.details"
		description: qsTr("Expand tool call inputs and outputs initially in new sessions.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["tui", "details"])
		onResetClicked: section.resetPath(["tui", "details"])

		Switch {
			accessibleName: qsTr("Expand tool details by default")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["tui", "details"], false)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["tui", "details"], val))
		}
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		topPadding: 14
		bottomPadding: 4
		text: qsTr("Network")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["proxy"]]
		objectName: "generalProxyRow"
		label: qsTr("Global proxy")
		badge: "proxy"
		description: qsTr("Default proxy for providers (unless overridden), webfetch, remote MCP servers (excluding localhost), and updates.")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["proxy"])
		onResetClicked: {
			section.forceActiveFocus()
			section.editingCustomProxy = false
			section.customProxyDraft = ""
			generalProxyUrlField.text = ""
			generalProxyModeSelect.value = "system"
			section.mutate(() => section.editor.removeAt(["proxy"]))
		}

		SelectField {
			id: generalProxyModeSelect
			objectName: "generalProxyModeSelect"
			width: parent.width
			options: [
				{ value: "system", label: qsTr("Follow system settings (default)") },
				{ value: "none", label: qsTr("No proxy (direct)") },
				{ value: "custom", label: qsTr("Custom proxy") }
			]
			onActivated: val => section.mutate(() => {
				if (val === "system") {
					section.editingCustomProxy = false
					section.editor.removeAt(["proxy"])
				} else if (val === "none") {
					section.editingCustomProxy = false
					section.editor.setValueAt(["proxy"], "none")
				} else if (val === "custom") {
					section.editingCustomProxy = true
					const draft = section.customProxyDraft.trim()
					if (draft !== "")
						section.editor.setValueAt(["proxy"], draft)
				}
			})
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["proxy"]]
		visible: section.effectiveProxyMode === "custom"
		label: qsTr("Proxy URL")
		description: qsTr("Supports http://, https://, socks5://, socks5h://, socks4://, socks4a://, and {env:VAR}. Use socks5h:// or socks4a:// to proxy DNS queries.")
		showDivider: true

		DialogField {
			id: generalProxyUrlField
			objectName: "generalProxyUrlField"
			width: parent.width
			placeholderText: qsTr("http://127.0.0.1:7890 or socks5h://127.0.0.1:1080")
			errorText: section.effectiveProxyMode === "custom" ? section.proxyUrlError(text) : ""
			onEdited: {
				section.editingCustomProxy = true
				section.customProxyDraft = text
				const trimmed = text.trim()
				section.mutate(() => {
					if (trimmed === "")
						section.editor.removeAt(["proxy"])
					else
						section.editor.setValueAt(["proxy"], trimmed)
				})
			}
			onEditingFinished: {
				const trimmed = text.trim()
				if (text !== trimmed)
					text = trimmed
				section.customProxyDraft = trimmed
				section.mutate(() => {
					if (trimmed === "")
						section.editor.removeAt(["proxy"])
					else
						section.editor.setValueAt(["proxy"], trimmed)
				})
			}
		}
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		topPadding: 14
		bottomPadding: 4
		text: qsTr("Updates")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["update", "check"]]
		objectName: "generalUpdateCheckRow"
		label: qsTr("Update checks")
		badge: "update.check"
		description: qsTr("When ref checks GitHub Releases for newer versions.")
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["update", "check"])
		onResetClicked: {
			section.resetPath(["update", "check"])
			updateCheckSelect.value = "startup"
		}

		SelectField {
			id: updateCheckSelect
			objectName: "generalUpdateCheckSelect"
			width: parent.width
			options: [
				{ value: "startup", label: qsTr("On startup (default)") },
				{ value: "manual", label: qsTr("Manual only") },
				{ value: "off", label: qsTr("Disabled") }
			]
			onActivated: val => section.mutate(() => {
				if (val === "startup")
					section.editor.removeAt(["update", "check"])
				else
					section.editor.setStringAt(["update", "check"], val)
			})
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["update", "prerelease"]]
		objectName: "generalUpdatePrereleaseRow"
		label: qsTr("Include prereleases")
		badge: "update.prerelease"
		description: qsTr("Check for and offer pre-release versions in addition to stable releases.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["update", "prerelease"])
		onResetClicked: section.resetPath(["update", "prerelease"])

		Switch {
			objectName: "generalUpdatePrereleaseSwitch"
			accessibleName: qsTr("Include prereleases")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["update", "prerelease"], false)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["update", "prerelease"], val))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["update", "auto_download"]]
		objectName: "generalUpdateAutoDownloadRow"
		label: qsTr("Auto-download updates")
		badge: "update.auto_download"
		description: qsTr("Download update archives in the background before applying.")
		controlWidth: 0
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["update", "auto_download"])
		onResetClicked: section.resetPath(["update", "auto_download"])

		Switch {
			objectName: "generalUpdateAutoDownloadSwitch"
			accessibleName: qsTr("Auto-download updates")
			checked: section.editor.revision >= 0 && section.editor.boolAt(["update", "auto_download"], false)
			onToggled: val => section.mutate(() => section.editor.setValueAt(["update", "auto_download"], val))
		}
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		topPadding: 14
		bottomPadding: 4
		text: qsTr("Provider Filters")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["enabled_providers"]]
		label: qsTr("Enabled providers")
		badge: "enabled_providers"
		description: qsTr("When non-empty, only these provider IDs are loaded.")
		stacked: true
		showDivider: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["enabled_providers"])
		onResetClicked: { section.resetPath(["enabled_providers"]); enabledProvidersEditor.resetState() }

		StringListEditor {
			id: enabledProvidersEditor
			objectName: "enabledProvidersEditor"
			width: parent.width
			monospace: true
			placeholderText: qsTr("Provider ID (e.g. anthropic)")
			emptyText: qsTr("All configured providers enabled")
			onValuesModified: vals => section.mutate(() => section.editor.setStringListAt(["enabled_providers"], vals))
		}
	}

	FormRow {
		subscriptionEditor: section.editor
		subscriptionPaths: [["disabled_providers"]]
		label: qsTr("Disabled providers")
		badge: "disabled_providers"
		description: qsTr("Provider IDs listed here are skipped even if configured or in environment.")
		stacked: true
		showReset: section.editor.revision >= 0 && section.editor.contains(["disabled_providers"])
		onResetClicked: { section.resetPath(["disabled_providers"]); disabledProvidersEditor.resetState() }

		StringListEditor {
			id: disabledProvidersEditor
			objectName: "disabledProvidersEditor"
			width: parent.width
			monospace: true
			placeholderText: qsTr("Provider ID to disable")
			emptyText: qsTr("No providers disabled")
			onValuesModified: vals => section.mutate(() => section.editor.setStringListAt(["disabled_providers"], vals))
		}
	}
}
