pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls
import QtQml.Models
import org.kde.syntaxhighlighting
import RefGui

// Full graphical and raw JSONC editor for `profiles.json` profiles and remote subscriptions.
FocusScope {
	id: dialog
	objectName: "configDialog"

	readonly property ConfigEditorController editor: Workspace.configEditor
	readonly property bool open: Workspace.dialog !== ""
	readonly property int edgeMargin: dialog.width < 460 ? 12 : Theme.overlayEdgeMargin
	property bool entered: false
	property string selectedCategory: "general"
	property bool creatingNew: false
	property bool confirmingDelete: false
	property string createMode: "local" // "local" | "url"
	property string createSubError: ""
	property bool editingSubscription: false
	property string editSubError: ""
	// `{ type: "close" | "quitWindow" | "load" | "new" | "activate" | "reload" | "subscribe" | "unlinkSubscription", file?: string }` or null
	property var pendingDirtyAction: null
	property var continueAfterSave: null
	property bool rawMutating: false
	property string lastEditorText: ""
	property string syncedText: ""
	property string syncedRaw: ""
	property string previewText: ""
	property bool confirmingReset: false
	property bool showChanges: false
	readonly property bool showingPreview: editor.mode === "json" && previewText !== ""
	readonly property TextEdit activeTextEdit: showingPreview ? previewEditor : rawEditor
	readonly property bool canCreateSelected: editor.canEdit && !editor.selectedFileExists && !isSubscribedProfile
	readonly property bool canSave: editor.canEdit && !editor.busy && !showingPreview && !hasBlockingError
		&& (effectiveDirty || canCreateSelected)
	readonly property bool canReset: editor.canEdit && (editor.editStatus === "ready" || editor.editStatus === "conflict") && !editor.busy && !hasBlockingError && !pendingDirtyAction
	readonly property var changes: editor.subscriptionChanges
	property bool sectionHasError: false
	property bool sectionHasPending: false

	signal quitWindowConfirmed()

	readonly property var intervalPresets: [15, 60, 360, 1440]
	readonly property int defaultIntervalMinutes: 60
	readonly property int minIntervalMinutes: 5

	readonly property bool isExternalProfile: editor.selectedFileExternal
	readonly property bool isSubscribedProfile: editor.selectedFileSubscribed
	readonly property bool canDeleteProfile: editor.selectedFileExists || editor.selectedFileExternal || editor.files.length > 1
	readonly property string selectedSubUrl: String(editor.selectedSubscription.url ?? "")
	readonly property string selectedSubHost: subscriptionHost(selectedSubUrl)
	readonly property string selectedSubError: {
		switch (editor.editStatus) {
		case "conflict": return qsTr("Upstream conflict. Reset the conflicting items together or reset all, then save.")
		case "trust_required": return qsTr("The destination changed. Review the source and create a separate subscription.")
		case "drift": return qsTr("Local file drifted from subscription baseline. You can still save locally, refresh to review changes, or unlink.")
		case "baseline_missing": return qsTr("Subscription baseline missing. You can still save locally, refresh, or unlink.")
		case "damaged": return qsTr("Subscription state unavailable. Keep a copy and reload or explicitly unlink.")
		default: return String(editor.selectedSubscription.lastError ?? "")
		}
	}
	readonly property bool selectedSubAuto: Boolean(editor.selectedSubscription.autoUpdate)
	readonly property int selectedSubInterval: {
		const raw = Number(editor.selectedSubscription.intervalMinutes ?? defaultIntervalMinutes)
		return (Number.isFinite(raw) && raw > 0) ? Math.trunc(raw) : defaultIntervalMinutes
	}
	readonly property string subscriptionScheduleText: !isSubscribedProfile
		? ""
		: (selectedSubAuto ? qsTr("Auto · every %1m").arg(selectedSubInterval) : qsTr("Manual"))
	readonly property string subscriptionTimestampText: {
		const updated = Number(editor.selectedSubscription.lastUpdatedAt ?? 0)
		if (updated > 0)
			return qsTr("Updated %1").arg(Format.relativeTime(updated))
		const checked = Number(editor.selectedSubscription.lastCheckedAt ?? 0)
		if (checked > 0)
			return qsTr("Checked %1").arg(Format.relativeTime(checked))
		return ""
	}
	readonly property string subscriptionTimestampFull: {
		const updated = Number(editor.selectedSubscription.lastUpdatedAt ?? 0)
		if (updated > 0)
			return Format.fullDateTime(updated)
		const checked = Number(editor.selectedSubscription.lastCheckedAt ?? 0)
		if (checked > 0)
			return Format.fullDateTime(checked)
		return ""
	}
	readonly property string displayHeaderPath: {
		const file = editor.selectedFile
		const isAbs = file.startsWith("/") || /^[A-Za-z]:[\\/]/.test(file)
		if (isExternalProfile || isAbs || editor.configDir === "")
			return file
		return editor.configDir + "/" + file
	}
	readonly property string reloadTooltipText: editor.selectedFileActive
		? qsTr("Reload and apply active configuration")
		: (isSubscribedProfile ? qsTr("Refresh remote subscription") : qsTr("Reload profile from disk"))

	readonly property bool effectiveDirty: editor.dirty
		|| (editor.mode === "visual" && (sectionHasPending || sectionHasError))
	readonly property bool hasBlockingError: editor.mode === "json"
		? (editor.parseError !== "")
		: sectionHasError

	readonly property var categories: [
		{ id: "general", title: qsTr("General"), icon: "file-text" },
		{ id: "providers", title: qsTr("Providers & Models"), icon: "model" },
		{ id: "agents", title: qsTr("Agents"), icon: "agent" },
		{ id: "permissions", title: qsTr("Permissions & Delays"), icon: "lock" },
		{ id: "mcp", title: qsTr("MCP Servers"), icon: "mcp" },
		{ id: "commands", title: qsTr("Commands & Context"), icon: "slash" }
	]

	readonly property var profileOptions: editor.files.map(entry => {
		const file = String(entry.file ?? "")
		const label = String(entry.label ?? "")
		const summary = String(entry.summary ?? "")
		const active = Boolean(entry.active)
		const isRemote = Boolean(entry.subscription && entry.subscription.url)
		const isExternal = Boolean(entry.isExternal)
		const base = label !== "" ? (label + " (" + file + ")") : file
		const activeTag = active ? (" " + qsTr("(Active)")) : ""
		const remoteTag = isRemote ? (" [" + qsTr("URL") + "]") : ""
		const externalTag = isExternal ? (" [" + qsTr("External") + "]") : ""
		return {
			label: base + activeTag + remoteTag + externalTag,
			value: file,
			description: summary
		}
	})

	readonly property int lineCount: activeTextEdit.lineCount
	readonly property string lineNumbersText: {
		const count = Math.max(1, lineCount)
		if (count * String(count).length + count - 1 > TextEditSupport.maxHighlightChars)
			return ""
		const lines = []
		for (let i = 1; i <= count; ++i)
			lines.push(String(i))
		return lines.join("\n")
	}

	function refreshPreview(): void {
		previewText = ""
		if (editor.mode === "json" && editor.selectedFileExists && !effectiveDirty && editor.parseError === "")
			previewText = TextEditSupport.indentedConfigPreview(editor.rawText)
		jsonScroller.contentX = 0
		jsonScroller.contentY = 0
	}

	function editOriginal(): void {
		previewText = ""
		jsonScroller.contentX = 0
		jsonScroller.contentY = 0
		rawEditor.forceActiveFocus()
	}

	function syncRaw(): void {
		if (rawMutating)
			return
		rawMutating = true
		if (rawEditor.text !== editor.rawText)
			rawEditor.text = editor.rawText
		lastEditorText = rawEditor.text
		syncedText = rawEditor.text
		syncedRaw = editor.rawText
		rawMutating = false
	}

	function requestReset(target: var, all: bool): void {
		if (!canReset)
			return
		if (all && !confirmingReset) {
			confirmingReset = true
			return
		}
		confirmingReset = false
		// A rename during focus loss can turn a previously selected ID into a
		// removal. Require a new click in that case, but allow unrelated edits.
		const selection = () => {
			if (all)
				return ""
			const ids = Fields.toArray(target.ids)
			const paths = Fields.toArray(target.draftPaths).map(path => JSON.stringify(Fields.toArray(path)))
			return JSON.stringify(Fields.toArray(dialog.changes).filter(row =>
				Fields.toArray(row.target.ids).some(id => ids.includes(id)) || paths.includes(JSON.stringify(Fields.toArray(row.path)))
			).map(row => [Fields.toArray(row.path), row.kind, row.blocked]))
		}
		const original = selection()
		editor.setDraftSelection(rawEditor.selectionStart, rawEditor.selectionEnd)
		focusSink.forceActiveFocus()
		if (!commitSectionPending() || hasBlockingError || selection() !== original)
			return
		editor.resetOverrides(target, all)
	}

	function undoReset(redo: bool): void {
		if (!canReset)
			return
		confirmingReset = false
		editor.setDraftSelection(rawEditor.selectionStart, rawEditor.selectionEnd)
		focusSink.forceActiveFocus()
		if (commitSectionPending() && !hasBlockingError)
			editor.undoReset(redo)
	}

	function commitSectionPending() {
		if (editor.mode !== "visual" || !sectionLoader.item)
			return true
		switch (selectedCategory) {
		case "providers": return (sectionLoader.item as ConfigProvidersSection).commitPending()
		case "agents": return (sectionLoader.item as ConfigAgentsSection).commitPending()
		case "permissions": return (sectionLoader.item as ConfigPermissionsSection).commitPending()
		case "mcp": return (sectionLoader.item as ConfigMcpSection).commitPending()
		case "commands": return (sectionLoader.item as ConfigCommandsSection).commitPending()
		default: return (sectionLoader.item as ConfigGeneralSection).commitPending()
		}
	}

	function resetSectionSubEditors() {
		if (!sectionLoader.item)
			return
		switch (selectedCategory) {
		case "providers": (sectionLoader.item as ConfigProvidersSection).resetSubEditors(); break
		case "agents": (sectionLoader.item as ConfigAgentsSection).resetSubEditors(); break
		case "permissions": (sectionLoader.item as ConfigPermissionsSection).resetSubEditors(); break
		case "mcp": (sectionLoader.item as ConfigMcpSection).resetSubEditors(); break
		case "commands": (sectionLoader.item as ConfigCommandsSection).resetSubEditors(); break
		default: (sectionLoader.item as ConfigGeneralSection).resetSubEditors(); break
		}
	}

	function closeImmediate() {
		previewText = ""
		editor.clearResetHistory()
		Workspace.closeDialog()
	}

	function formatIntervalPreset(minutes) {
		return minutes < 60 ? (minutes + "m") : (Math.round(minutes / 60) + "h")
	}

	function subscriptionHost(rawUrl) {
		const trimmed = String(rawUrl ?? "").trim()
		if (trimmed === "")
			return ""
		let authority = trimmed.replace(/^[a-z][a-z\d+.-]*:\/\//i, "")
		const pathEnd = authority.search(/[/?#]/)
		if (pathEnd >= 0)
			authority = authority.slice(0, pathEnd)
		const atIndex = authority.lastIndexOf("@")
		if (atIndex >= 0)
			authority = authority.slice(atIndex + 1)
		return authority
	}

	function isValidSubscriptionUrl(raw) {
		const trimmed = String(raw ?? "").trim()
		if (trimmed === "" || /\s/.test(trimmed))
			return false
		return /^https?:\/\/[^\s/?#]+(\S*)$/i.test(trimmed)
	}

	function validateSubForm(urlText, autoUpdate, intervalField) {
		const trimmed = String(urlText ?? "").trim()
		if (trimmed === "")
			return qsTr("Subscription URL is required.")
		if (!isValidSubscriptionUrl(trimmed))
			return qsTr("Enter a valid http:// or https:// URL.")
		if (!autoUpdate)
			return ""
		if (intervalField.hasError
				|| typeof intervalField.value !== "number"
				|| !Number.isInteger(intervalField.value)
				|| intervalField.value < minIntervalMinutes) {
			return qsTr("Interval must be an integer of at least %1 minutes.").arg(minIntervalMinutes)
		}
		return ""
	}

	function resetCreateForm() {
		createMode = "local"
		createSubError = ""
		newProfileLabelField.text = ""
		newProfileFileField.text = ""
		cloneProfileSwitch.checked = true
		createSubUrlField.text = ""
		createSubNameField.text = ""
		createSubFileField.text = ""
		createSubAutoSwitch.checked = true
		createSubIntervalField.value = defaultIntervalMinutes
		createSubIntervalField.resetState()
		createSubStartupSwitch.checked = true
	}

	function resetEditSubForm() {
		editSubError = ""
		const sub = editor.selectedSubscription
		let fallbackName = ""
		for (let i = 0; i < editor.files.length; ++i) {
			if (String(editor.files[i].file ?? "") === editor.selectedFile) {
				fallbackName = String(editor.files[i].label ?? "")
				break
			}
		}
		editSubUrlField.text = String(sub.url ?? "")
		editSubNameField.text = String(sub.name ?? "") !== "" ? String(sub.name) : fallbackName
		editSubAutoSwitch.checked = sub.url ? Boolean(sub.autoUpdate) : true
		const rawInterval = Number(sub.intervalMinutes ?? defaultIntervalMinutes)
		editSubIntervalField.value = (Number.isFinite(rawInterval) && rawInterval >= minIntervalMinutes)
			? Math.trunc(rawInterval)
			: defaultIntervalMinutes
		editSubIntervalField.resetState()
		editSubStartupSwitch.checked = sub.url ? Boolean(sub.updateOnStartup) : true
	}

	function submitCreateProfile() {
		if (effectiveDirty || editor.busy)
			return
		focusSink.forceActiveFocus()
		if (createMode === "url") {
			const err = validateSubForm(createSubUrlField.text, createSubAutoSwitch.checked, createSubIntervalField)
			if (err !== "") {
				createSubError = err
				return
			}
			createSubError = ""
			const interval = (createSubAutoSwitch.checked && typeof createSubIntervalField.value === "number")
				? Math.trunc(createSubIntervalField.value)
				: defaultIntervalMinutes
			creatingNew = false
			editor.createSubscriptionProfile(
				createSubUrlField.text,
				createSubNameField.text,
				createSubFileField.text,
				createSubAutoSwitch.checked,
				interval,
				createSubStartupSwitch.checked)
			return
		}
		creatingNew = false
		editor.createProfile(newProfileLabelField.text, cloneProfileSwitch.checked, newProfileFileField.text)
	}

	function submitEditSubscription() {
		if (effectiveDirty || editor.busy)
			return
		focusSink.forceActiveFocus()
		const err = validateSubForm(editSubUrlField.text, editSubAutoSwitch.checked, editSubIntervalField)
		if (err !== "") {
			editSubError = err
			return
		}
		editSubError = ""
		const interval = (editSubAutoSwitch.checked && typeof editSubIntervalField.value === "number")
			? Math.trunc(editSubIntervalField.value)
			: defaultIntervalMinutes
		editingSubscription = false
		editor.saveSubscription(
			editor.selectedFile,
			editSubUrlField.text,
			editSubNameField.text,
			editSubAutoSwitch.checked,
			interval,
			editSubStartupSwitch.checked)
	}

	function executeAction(action) {
		confirmingReset = false
		if (!action)
			return
		focusSink.forceActiveFocus()
		if (action.type === "close") {
			closeImmediate()
		} else if (action.type === "quitWindow") {
			closeImmediate()
			quitWindowConfirmed()
		} else if (action.type === "load") {
			creatingNew = false
			confirmingDelete = false
			editingSubscription = false
			resetSectionSubEditors()
			editor.loadFile(action.file)
		} else if (action.type === "new") {
			confirmingDelete = false
			editingSubscription = false
			resetCreateForm()
			creatingNew = true
			newProfileLabelField.inputItem.forceActiveFocus()
		} else if (action.type === "subscribe") {
			creatingNew = false
			confirmingDelete = false
			resetEditSubForm()
			editingSubscription = true
			editSubUrlField.inputItem.forceActiveFocus()
		} else if (action.type === "unlinkSubscription") {
			creatingNew = false
			confirmingDelete = false
			editingSubscription = false
			editor.unlinkSubscription(action.file)
		} else if (action.type === "activate") {
			creatingNew = false
			confirmingDelete = false
			editingSubscription = false
			resetSectionSubEditors()
			editor.activateProfile(action.file)
		} else if (action.type === "delete") {
			resetSectionSubEditors()
			editor.deleteProfile(action.file)
		} else if (action.type === "reload") {
			creatingNew = false
			confirmingDelete = false
			editingSubscription = false
			resetSectionSubEditors()
			editor.reloadFromDisk()
		}
	}

	function guardOrRun(action) {
		if (editor.busy)
			return
		confirmingReset = false
		focusSink.forceActiveFocus()
		if (effectiveDirty) {
			creatingNew = false
			confirmingDelete = false
			editingSubscription = false
			pendingDirtyAction = action
			return
		}
		pendingDirtyAction = null
		executeAction(action)
	}

	function finishResetReview(ticket: string, accept: bool): void {
		if (!editor || !ticket)
			return
		const current = entered && enabled && visible && Workspace.dialog === DialogId.config
			&& reviewPopup.opened && reviewPopup.ticket === ticket && !sectionHasPending
			&& !hasBlockingError && !pendingDirtyAction && !continueAfterSave && !confirmingReset
		editor.resolveResetReview(ticket, accept && current)
	}

	function cancelReview(): bool {
		if (!reviewPopup.ticket)
			return false
		finishResetReview(reviewPopup.ticket, false)
		return true
	}

	function requestClose() {
		if (cancelReview())
			return
		guardOrRun({ type: "close" })
	}

	function requestQuitWindow() {
		if (cancelReview() || editor.busy)
			return false
		focusSink.forceActiveFocus()
		if (effectiveDirty) {
			creatingNew = false
			confirmingDelete = false
			pendingDirtyAction = { type: "quitWindow" }
			return false
		}
		pendingDirtyAction = null
		return true
	}

	function triggerSave(): bool {
		return saveFlow.start(null)
	}

	function categoryBadge(catId) {
		if (editor.revision < 0)
			return ""
		if (catId === "providers") {
			const n = editor.keysAt(["provider"]).length
			return n > 0 ? String(n) : ""
		}
		if (catId === "agents") {
			const n = editor.keysAt(["agent"]).length
			return n > 0 ? String(n) : ""
		}
		if (catId === "mcp") {
			const n = editor.keysAt(["mcp"]).length
			return n > 0 ? String(n) : ""
		}
		if (catId === "commands") {
			const n = editor.keysAt(["command"]).length
			return n > 0 ? String(n) : ""
		}
		return ""
	}

	function selectCategory(catId) {
		if (selectedCategory === catId)
			return
		focusSink.forceActiveFocus()
		if (!commitSectionPending() || sectionHasError)
			return
		selectedCategory = catId
		sectionScroller.contentY = 0
	}

	anchors.fill: parent
	focus: true

	// Sibling focus target outside `panel` so `focusSink.forceActiveFocus()` blurs active TextInputs.
	Item {
		id: focusSink
	}

	Component.onCompleted: {
		entered = true
		focusSink.forceActiveFocus()
		reviewPopup.syncReview()
		if (!editor.dirty)
			editor.open(Workspace.effectiveCwd)
		profileSelect.value = editor.selectedFile
		syncRaw()
		refreshPreview()
		if (Boolean(Workspace.dialogArgs.confirmQuitWindow) && editor.dirty)
			pendingDirtyAction = { type: "quitWindow" }
	}

	Component.onDestruction: {
		entered = false
		if (saveFlow && saveFlow.owner)
			saveFlow.owner.cancel()
		if (reviewPopup)
			cancelReview()
	}

	Keys.onPressed: event => {
		if ((event.modifiers & (Qt.ControlModifier | Qt.MetaModifier)) && event.key === Qt.Key_S) {
			dialog.triggerSave()
			event.accepted = true
			return
		}
		if (event.key === Qt.Key_Escape) {
			if (dialog.cancelReview()) {
				event.accepted = true
				return
			}
			if (dialog.confirmingReset) {
				dialog.confirmingReset = false
				event.accepted = true
				return
			}
			if (Boolean(dialog.pendingDirtyAction)) {
				dialog.pendingDirtyAction = null
				event.accepted = true
				return
			}
			if (dialog.creatingNew) {
				dialog.creatingNew = false
				event.accepted = true
				return
			}
			if (dialog.editingSubscription) {
				dialog.editingSubscription = false
				event.accepted = true
				return
			}
			if (dialog.confirmingDelete) {
				dialog.confirmingDelete = false
				event.accepted = true
				return
			}
			dialog.requestClose()
			event.accepted = true
		}
	}

	TapHandler {
		gesturePolicy: TapHandler.ReleaseWithinBounds
		onTapped: dialog.requestClose()
	}

	QtObject {
		id: saveFlow
		property var owner: null
		property var attempt: null

		function active(source: ConfigEditorController): bool {
			return dialog.entered && dialog.enabled && Workspace.dialog === DialogId.config && source && dialog.editor === source
				&& source.canEdit && !source.busy
		}

		function ready(source: ConfigEditorController): bool {
			return active(source) && dialog.canSave && (source.dirty || dialog.canCreateSelected)
		}

		function start(action: var): bool {
			const source = dialog.editor
			const before = attempt
			if (!active(source) || !dialog.canSave)
				return false
			focusSink.forceActiveFocus()
			if (before !== attempt || !active(source) || (source.mode === "visual" && !dialog.commitSectionPending()))
				return false
			if (before !== attempt || !ready(source))
				return false
			dialog.confirmingReset = false
			if (before !== attempt || !ready(source))
				return false

			// Clearing the old action is observable. A nested start, even one
			// that has already finished, supersedes this call.
			const call = ({})
			attempt = call
			if (attempt !== call)
				return false
			if (owner)
				owner.cancel()
			if (attempt !== call || owner || !ready(source))
				return false
			if (!action) {
				source.save()
				return true
			}

			const record = saveWatch.createObject(dialog, { source, action })
			if (!record)
				return false
			if (attempt !== call || owner) {
				record.cancel()
				return false
			}
			owner = record
			if (owner === record && attempt === call)
				dialog.continueAfterSave = action
			if (owner !== record || attempt !== call || !ready(source) || dialog.pendingDirtyAction) {
				record.cancel()
				return false
			}
			record.listen()
			source.save()
			if (owner === record && !record.started) {
				record.cancel()
				return false
			}
			return true
		}
	}

	// A successful install publishes files while still saving. Once installed,
	// another busy entry (even before we see the old exit), a draft change or
	// another baseline revokes this listener. Only saved can grant continuation.
	Component {
		id: saveWatch
		QtObject {
			id: request
			required property ConfigEditorController source
			required property var action
			property int launchRevision
			property bool started: false
			property bool listening: false
			property bool installed: false
			property bool invalid: false
			property bool settling: false
			property string file: ""

			// Keep one ordinary signal connection per attempt, with the same
			// function for disconnect. Never dispatch saved via a shared owner.
			readonly property var receive: function handleSaved() { request.finish() }

			function listen(): void {
				launchRevision = source.revision
				source.saved.connect(receive)
				listening = true
				watch.target = source
			}

			function cancel(): void {
				if (invalid)
					return
				invalid = true
				if (watch)
					watch.target = null
				if (windowWatch)
					windowWatch.target = null
				if (listening && source)
					source.saved.disconnect(receive)
				if (saveFlow.owner === request) {
					saveFlow.owner = null
					if (!saveFlow.owner && dialog.continueAfterSave !== null)
						dialog.continueAfterSave = null
				}
				if (dialog.entered)
					request.destroy()
			}

			function eligible(): bool {
				return !invalid && saveFlow.owner === request && started && installed && action
					&& saveFlow.active(source) && !source.dirty && !dialog.effectiveDirty
					&& source.selectedFile === file && !dialog.pendingDirtyAction
			}

			function finish(): void {
				if (invalid || settling || !installed)
					return
				if (!eligible()) {
					cancel()
					return
				}
				settling = true
				const next = action
				dialog.continueAfterSave = null
				if (eligible())
					dialog.previewText = ""
				// Both assignments can run direct handlers. Stay connected through
				// the last check, then detach before invoking the action itself.
				if (!eligible()) {
					cancel()
					return
				}
				const call = saveFlow.attempt
				cancel()
				if (saveFlow.attempt === call && !saveFlow.owner && !dialog.pendingDirtyAction
						&& saveFlow.active(source) && !source.dirty && !dialog.effectiveDirty && source.selectedFile === file)
					dialog.executeAction(next)
			}

			function changed(): void {
				if (installed || !source.saving)
					cancel()
			}

			// DialogHost can retain a closing item through its fade-out.
			property Connections windowWatch: Connections {
				target: Workspace
				function onDialogChanged(): void {
					if (Workspace.dialog !== DialogId.config)
						request.cancel()
				}
			}

			property Connections watch: Connections {
				target: null
				function onBusyStateChanged(): void {
					const e = request.source
					if (e.loading || e.resetReview.ticket || (e.saving && request.started))
						request.cancel()
					else if (e.saving)
						request.started = true
					else if (!request.eligible())
						request.cancel()
				}
				function onFilesChanged(): void {
					if (request.invalid)
						return
					const e = request.source
					if (saveFlow.owner !== request || !request.started || request.installed || !e.saving
							|| e.loading || e.resetReview.ticket || !e.canEdit) {
						request.cancel()
						return
					}
					// An older install can still be publishing after its draft handler
					// starts this save. Every new baseline advances revision before files.
					if (e.revision === request.launchRevision) {
						if (e.dirty || (!e.selectedFileExists && !e.selectedFileSubscribed))
							return
						request.cancel()
						return
					}
					if (e.dirty) {
						request.cancel()
						return
					}
					request.file = e.selectedFile
					request.installed = true
				}
				function onDraftEditsChanged(): void { request.changed() }
				function onDirtyChanged(): void { request.changed() }
				function onModeChanged(): void { request.changed() }
				function onErrorTextChanged(): void { request.changed() }
				function onSaveFailed(): void { request.cancel() }
			}
		}
	}

	Connections {
		target: dialog.editor
		function onBusyStateChanged(): void { reviewPopup.syncReview() }
		function onFilesChanged() {
			profileSelect.value = dialog.editor.selectedFile
			dialog.editingSubscription = false
			dialog.confirmingDelete = false
			dialog.confirmingReset = false
			dialog.showChanges = false
			dialog.syncRaw()
			TextEditSupport.clearUndoHistory(rawEditor.textDocument)
			dialog.refreshPreview()
		}
		function onModeChanged(): void { dialog.refreshPreview() }
		function onRawTextChanged(): void {
			if (dialog.editor.dirty)
				dialog.previewText = ""
			dialog.syncRaw()
		}
		function onOverrideResetRequested(target: var): void { dialog.requestReset(target, false) }
		function onDraftReplaced(start: int, end: int): void {
			dialog.confirmingReset = false
			dialog.previewText = ""
			dialog.resetSectionSubEditors()
			TextEditSupport.clearUndoHistory(rawEditor.textDocument)
			if (dialog.editor.mode === "json") {
				rawEditor.select(Math.min(start, rawEditor.length), Math.min(end, rawEditor.length))
				rawEditor.forceActiveFocus()
			}
		}
		function onSaved(): void {
			if (!saveFlow.owner && !dialog.pendingDirtyAction && saveFlow.active(dialog.editor) && !dialog.editor.dirty)
				dialog.previewText = ""
		}
	}

	Component {
		id: generalComp
		ConfigGeneralSection {
			id: genSec
			editor: dialog.editor
			Binding { target: dialog; property: "sectionHasError"; value: genSec.hasValidationError }
			Binding { target: dialog; property: "sectionHasPending"; value: genSec.hasPendingChanges }
		}
	}
	Component {
		id: providersComp
		ConfigProvidersSection {
			id: provSec
			editor: dialog.editor
			Binding { target: dialog; property: "sectionHasError"; value: provSec.hasValidationError }
			Binding { target: dialog; property: "sectionHasPending"; value: provSec.hasPendingChanges }
		}
	}
	Component {
		id: agentsComp
		ConfigAgentsSection {
			id: agSec
			editor: dialog.editor
			Binding { target: dialog; property: "sectionHasError"; value: agSec.hasValidationError }
			Binding { target: dialog; property: "sectionHasPending"; value: agSec.hasPendingChanges }
		}
	}
	Component {
		id: permissionsComp
		ConfigPermissionsSection {
			id: permSec
			editor: dialog.editor
			Binding { target: dialog; property: "sectionHasError"; value: permSec.hasValidationError }
			Binding { target: dialog; property: "sectionHasPending"; value: permSec.hasPendingChanges }
		}
	}
	Component {
		id: mcpComp
		ConfigMcpSection {
			id: mcpSec
			editor: dialog.editor
			Binding { target: dialog; property: "sectionHasError"; value: mcpSec.hasValidationError }
			Binding { target: dialog; property: "sectionHasPending"; value: mcpSec.hasPendingChanges }
		}
	}
	Component {
		id: commandsComp
		ConfigCommandsSection {
			id: cmdSec
			editor: dialog.editor
			Binding { target: dialog; property: "sectionHasError"; value: cmdSec.hasValidationError }
			Binding { target: dialog; property: "sectionHasPending"; value: cmdSec.hasPendingChanges }
		}
	}

	component StatusBanner: Rectangle {
		id: banner
		property string tone: "info" // "info" | "warn" | "error"
		property string message: ""

		width: parent ? parent.width : 600
		implicitHeight: bannerLabel.implicitHeight + 16
		radius: Theme.radiusSmall + 2
		color: tone === "error" ? Theme.errorSurface : (tone === "warn" ? Theme.warningSurface : Theme.codeBackground)
		border.color: tone === "error" ? Theme.errorBorder : (tone === "warn" ? Theme.warningBorder : Theme.border)

		Icon {
			id: bannerIcon
			x: 12
			y: 9
			name: banner.tone === "error" ? "error" : (banner.tone === "warn" ? "warning" : "info")
			size: 16
			color: banner.tone === "error" ? Theme.dangerText : (banner.tone === "warn" ? Theme.warningText : Theme.infoText)
		}

		Text {
			id: bannerLabel
			textFormat: Text.PlainText
			anchors {
				left: bannerIcon.right
				leftMargin: 8
				right: parent.right
				rightMargin: 12
				verticalCenter: parent.verticalCenter
			}
			text: banner.message
			color: banner.tone === "error" ? Theme.dangerText : (banner.tone === "warn" ? Theme.warningText : Theme.text)
			font.pixelSize: Theme.smallFontSize
			wrapMode: Text.Wrap
		}
	}

	component CompactActionButton: Rectangle {
		id: compactBtn
		property string text: ""
		property string iconName: ""
		property bool active: false
		property bool danger: false
		property int horizontalPadding: 9
		signal clicked()

		implicitWidth: compactRow.implicitWidth + 2 * horizontalPadding
		implicitHeight: 28
		radius: Theme.radiusSmall + 2
		color: compactBtn.active
			? Theme.userBubble
			: (compactHover.hovered && compactBtn.enabled ? Theme.surfaceHover : Theme.surface)
		border.width: 1
		border.color: compactBtn.active
			? Theme.userBubbleBorder
			: (compactBtn.danger && compactHover.hovered && compactBtn.enabled ? Theme.errorBorder : Theme.border)
		opacity: compactBtn.enabled ? 1 : Theme.disabledOpacity

		Row {
			id: compactRow
			anchors.centerIn: parent
			spacing: 5

			Icon {
				visible: compactBtn.iconName !== ""
				anchors.verticalCenter: parent.verticalCenter
				name: compactBtn.iconName
				size: 16
				color: compactBtn.danger ? Theme.dangerText : (compactBtn.active ? Theme.accentText : Theme.textMuted)
			}

			Text {
				textFormat: Text.PlainText
				visible: compactBtn.text !== ""
				anchors.verticalCenter: parent.verticalCenter
				text: compactBtn.text
				color: compactBtn.danger ? Theme.dangerText : (compactBtn.active ? Theme.accentText : Theme.text)
				font.pixelSize: Theme.smallFontSize
			}
		}

		HoverHandler { id: compactHover; enabled: compactBtn.enabled; cursorShape: Qt.PointingHandCursor }
		TapHandler { enabled: compactBtn.enabled; onTapped: compactBtn.clicked() }
		Accessible.role: Accessible.Button
		Accessible.name: compactBtn.text
		Accessible.onPressAction: if (compactBtn.enabled) compactBtn.clicked()
	}

	Popup {
		id: reviewPopup
		objectName: "configExtraResetReview"
		property string ticket: ""
		property int count: 0
		property int hiddenCount: 0

		// Keep the old ticket through the entire close transition, even if a new preview arrives.
		function syncReview(): void {
			if (!dialog.entered || !dialog.editor)
				return
			const review = dialog.editor.resetReview
			if (ticket) {
				if (ticket !== review.ticket && visible)
					close()
				return
			}
			if (!review.ticket)
				return
			ticket = review.ticket
			count = review.count
			hiddenCount = review.hiddenCount
			open()
		}

		modal: true
		focus: true
		closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside
		anchors.centerIn: parent
		padding: 16
		width: Math.min(420, Math.max(0, dialog.width - 2 * dialog.edgeMargin))
		height: Math.min(reviewText.implicitHeight + actions.height + 16 + 2 * padding,
			Math.max(0, dialog.height - 2 * dialog.edgeMargin))
		background: Rectangle { radius: Theme.radius; color: Theme.surface; border.color: Theme.border }
		onOpened: {
			reviewScroll.contentY = 0
			cancelButton.forceActiveFocus()
		}
		onClosed: {
			const closing = ticket
			ticket = ""
			dialog.finishResetReview(closing, false)
			syncReview()
		}

		contentItem: Item {
			Flickable {
				id: reviewScroll
				contentWidth: width
				anchors { top: parent.top; left: parent.left; right: parent.right; bottom: actions.top; bottomMargin: 16 }
				clip: true
				contentHeight: reviewText.implicitHeight
				boundsBehavior: Flickable.StopAtBounds
				ScrollBar.vertical: ThemedScrollBar {}
				Text {
					id: reviewText
					objectName: "configExtraResetMessage"
					width: parent.width
					textFormat: Text.PlainText
					wrapMode: Text.Wrap
					color: Theme.text
					font.pixelSize: Theme.secondaryFontSize
					text: qsTr("This will also reset %1 other changes (%2 hidden). Their grouping cannot be verified. Apply to draft only?")
						.arg(reviewPopup.count).arg(reviewPopup.hiddenCount)
				}
			}
			Row {
				id: actions
				anchors { bottom: parent.bottom; right: parent.right }
				spacing: 8
				CompactActionButton {
					id: cancelButton
					objectName: "configExtraResetCancel"
					text: qsTr("Cancel")
					active: activeFocus
					activeFocusOnTab: true
					KeyNavigation.tab: acceptButton
					KeyNavigation.backtab: acceptButton
					Keys.onReturnPressed: clicked()
					Keys.onEnterPressed: clicked()
					Keys.onSpacePressed: clicked()
					onClicked: dialog.finishResetReview(reviewPopup.ticket, false)
				}
				CompactActionButton {
					id: acceptButton
					objectName: "configExtraResetAccept"
					text: qsTr("Apply to draft")
					active: activeFocus
					activeFocusOnTab: true
					Keys.onReturnPressed: clicked()
					Keys.onEnterPressed: clicked()
					Keys.onSpacePressed: clicked()
					onClicked: dialog.finishResetReview(reviewPopup.ticket, true)
				}
			}
		}
	}

	Rectangle {
		id: panel
		objectName: "configDialogPanel"

		readonly property bool shown: dialog.entered && dialog.open
		property real dropOffset: shown ? 0 : Motion.dialogDrop

		readonly property int maxHeight: Math.max(0, dialog.height - 2 * dialog.edgeMargin)

		width: Math.min(Theme.configDialogWidth, Math.max(0, dialog.width - 2 * dialog.edgeMargin))
		height: Math.min(maxHeight, Math.min(Math.round(dialog.height * 0.84), Math.max(420, maxHeight)))
		x: Math.round((dialog.width - width) / 2)
		y: Math.max(dialog.edgeMargin, Math.round((dialog.height - height) / 2 - dropOffset))
		radius: Theme.radiusLarge
		color: Theme.surface
		border.color: Theme.border
		clip: true
		opacity: shown ? 1 : 0
		scale: shown ? 1 : Motion.popScale

		Behavior on dropOffset { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		Behavior on opacity { NumberAnimation { duration: panel.shown ? Motion.standard : Motion.quick; easing.type: Motion.ease } }
		Behavior on scale { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

		TapHandler { gesturePolicy: TapHandler.ReleaseWithinBounds }

		// ---- Header + Toolbar + Banners ----
		Column {
			id: topChrome
			width: parent.width
			spacing: 0

			// Title row
			Item {
				width: parent.width
				height: 52

				Row {
					anchors { left: parent.left; leftMargin: Theme.dialogPadding; right: closeButton.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
					spacing: 10

					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: qsTr("Configuration")
						color: Theme.text
						font { pixelSize: Theme.fontSize + 1; bold: true }
					}

					Rectangle {
						anchors.verticalCenter: parent.verticalCenter
						width: statusBadgeText.implicitWidth + 12
						height: 20
						radius: 10
						color: dialog.editor.selectedFileActive ? Theme.diffAddedBackground : Theme.warningSurface
						border.color: dialog.editor.selectedFileActive ? Theme.success : Theme.warningBorder

						Text {
							id: statusBadgeText
							textFormat: Text.PlainText
							anchors.centerIn: parent
							text: dialog.editor.selectedFileActive
								? qsTr("Active")
								: (dialog.isSubscribedProfile ? qsTr("Subscribed") : qsTr("Profile"))
							color: dialog.editor.selectedFileActive ? Theme.successText : Theme.warningText
							font.pixelSize: Theme.microFontSize
						}
					}

					Rectangle {
						visible: dialog.isSubscribedProfile && dialog.editor.selectedFileActive
						anchors.verticalCenter: parent.verticalCenter
						width: urlBadgeText.implicitWidth + 12
						height: 20
						radius: 10
						color: Theme.codeBackground
						border.color: Theme.border

						Text {
							id: urlBadgeText
							textFormat: Text.PlainText
							anchors.centerIn: parent
							text: qsTr("URL")
							color: Theme.infoText
							font.pixelSize: Theme.microFontSize
						}
					}

					Rectangle {
						visible: dialog.isExternalProfile
						anchors.verticalCenter: parent.verticalCenter
						width: externalBadgeText.implicitWidth + 12
						height: 20
						radius: 10
						color: Theme.codeBackground
						border.color: Theme.border

						Text {
							id: externalBadgeText
							textFormat: Text.PlainText
							anchors.centerIn: parent
							text: qsTr("External")
							color: Theme.textMuted
							font.pixelSize: Theme.microFontSize
						}
					}

					Rectangle {
						visible: dialog.effectiveDirty
						anchors.verticalCenter: parent.verticalCenter
						width: dirtyBadgeText.implicitWidth + 12
						height: 20
						radius: 10
						color: Theme.userBubble
						border.color: Theme.userBubbleBorder

						Text {
							id: dirtyBadgeText
							textFormat: Text.PlainText
							anchors.centerIn: parent
							text: qsTr("Unsaved")
							color: Theme.accentText
							font.pixelSize: Theme.microFontSize
						}
					}

					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						width: Math.max(0, parent.width - x)
						text: dialog.displayHeaderPath
						color: Theme.textMuted
						font { family: Theme.monoFamily; pixelSize: Theme.smallFontSize }
						elide: Text.ElideMiddle
					}
				}

				IconButton {
					id: closeButton
					objectName: "configCloseButton"
					anchors { right: parent.right; rightMargin: 14; verticalCenter: parent.verticalCenter }
					buttonSize: 28
					iconName: "close"
					Accessible.name: qsTr("Close")
					onClicked: dialog.requestClose()
				}
			}

			// Profile & Mode toolbar
			Item {
				width: parent.width
				height: 48

				SelectField {
					id: profileSelect
					objectName: "configProfileSelect"
					anchors {
						left: parent.left
						leftMargin: Theme.dialogPadding
						right: toolbarRight.left
						rightMargin: 10
						verticalCenter: parent.verticalCenter
					}
					options: dialog.profileOptions
					placeholderText: "ref.json"
					enabled: !dialog.editor.busy
					onActivated: targetFile => {
						profileSelect.value = dialog.editor.selectedFile
						if (targetFile !== "" && targetFile !== dialog.editor.selectedFile)
							dialog.guardOrRun({ type: "load", file: targetFile })
					}
				}

				Row {
					id: toolbarRight
					anchors { right: parent.right; rightMargin: Theme.dialogPadding; verticalCenter: parent.verticalCenter }
					spacing: 6

					DialogButton {
						objectName: "configActivateProfileButton"
						visible: !dialog.editor.selectedFileActive
						anchors.verticalCenter: parent.verticalCenter
						small: true
						kind: DialogButton.Primary
						enabled: !dialog.editor.busy
						text: qsTr("Set Active")
						onClicked: dialog.guardOrRun({ type: "activate", file: dialog.editor.selectedFile })
					}

					DialogButton {
						objectName: "configNewProfileButton"
						anchors.verticalCenter: parent.verticalCenter
						small: true
						enabled: !dialog.editor.busy
						text: qsTr("+ New")
						onClicked: {
							if (dialog.creatingNew) {
								dialog.creatingNew = false
								return
							}
							dialog.guardOrRun({ type: "new" })
						}
					}

					CompactActionButton {
						objectName: "configSubscribeButton"
						visible: !dialog.isSubscribedProfile
						anchors.verticalCenter: parent.verticalCenter
						iconName: "globe"
						text: qsTr("Subscribe")
						enabled: !dialog.editor.busy
						onClicked: {
							if (dialog.editingSubscription) {
								dialog.editingSubscription = false
								return
							}
							dialog.guardOrRun({ type: "subscribe" })
						}
					}

					IconButton {
						objectName: "configDeleteProfileButton"
						anchors.verticalCenter: parent.verticalCenter
						buttonSize: 32
						iconName: "trash"
						iconSize: 16
						enabled: dialog.canDeleteProfile && !dialog.editor.busy
						tooltipText: dialog.isExternalProfile ? qsTr("Remove external profile reference") : qsTr("Delete profile")
						Accessible.name: dialog.isExternalProfile ? qsTr("Remove external profile reference") : qsTr("Delete profile")
						onClicked: {
							dialog.creatingNew = false
							dialog.editingSubscription = false
							dialog.pendingDirtyAction = null
							dialog.confirmingDelete = !dialog.confirmingDelete
						}
					}

					IconButton {
						objectName: "configReloadButton"
						anchors.verticalCenter: parent.verticalCenter
						buttonSize: 32
						iconName: "retry"
						iconSize: 16
						enabled: !dialog.editor.busy
						tooltipText: dialog.reloadTooltipText
						Accessible.name: dialog.reloadTooltipText
						onClicked: dialog.guardOrRun({ type: "reload" })
					}

					Segmented {
						id: modeTabs
						enabled: !dialog.editor.busy
						objectName: "configModeTabs"
						anchors.verticalCenter: parent.verticalCenter
						width: 156
						height: 30
						model: [
							{ text: qsTr("Visual"), value: "visual" },
							{ text: qsTr("JSON"), value: "json" }
						]
						value: dialog.editor.mode
						onActivated: targetMode => {
							if (targetMode === dialog.editor.mode)
								return
							focusSink.forceActiveFocus()
							if (dialog.editor.mode === "visual") {
								if (!dialog.commitSectionPending() || dialog.hasBlockingError)
									return
							}
							if (dialog.editor.setMode(targetMode) && targetMode === "visual")
								dialog.resetSectionSubEditors()
						}
					}
				}
			}

			// Inline + New profile bar (Local or From URL)
			Rectangle {
				visible: dialog.creatingNew
				width: parent.width
				height: visible ? newBarColumn.implicitHeight + 20 : 0
				color: Theme.codeBackground

				Rectangle { width: parent.width; height: 1; color: Theme.border }

				Column {
					id: newBarColumn
					x: Theme.dialogPadding
					y: 10
					width: parent.width - 2 * Theme.dialogPadding
					spacing: 10

					Item {
						width: parent.width
						height: 30

						Segmented {
							id: createModeTabs
							objectName: "createModeTabs"
							anchors { left: parent.left; verticalCenter: parent.verticalCenter }
							width: 220
							height: 28
							model: [
								{ text: qsTr("Local"), value: "local" },
								{ text: qsTr("From URL"), value: "url" },
							]
							value: dialog.createMode
							onActivated: modeVal => {
								dialog.createMode = String(modeVal)
								dialog.createSubError = ""
							}
						}

						Row {
							anchors { right: parent.right; verticalCenter: parent.verticalCenter }
							spacing: 6

							DialogButton {
								small: true
								text: qsTr("Cancel")
								onClicked: dialog.creatingNew = false
							}

							DialogButton {
								objectName: "confirmCreateProfileButton"
								small: true
								kind: DialogButton.Primary
								enabled: !dialog.editor.busy
								text: qsTr("Create")
								onClicked: dialog.submitCreateProfile()
							}
						}
					}

					// Local profile form
					Item {
						visible: dialog.createMode === "local"
						width: parent.width
						height: Theme.fieldHeight

						DialogField {
							id: newProfileLabelField
							objectName: "newProfileLabelField"
							anchors { left: parent.left; right: newProfileFileField.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
							placeholderText: qsTr("Profile name (optional)")
							onAccepted: dialog.submitCreateProfile()
						}

						DialogField {
							id: newProfileFileField
							objectName: "newProfileFileField"
							width: Math.min(240, Math.round(parent.width * 0.3))
							anchors { right: cloneWrap.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
							placeholderText: qsTr("File name, e.g. work.json (optional)")
							onAccepted: dialog.submitCreateProfile()
						}

						Row {
							id: cloneWrap
							anchors { right: parent.right; verticalCenter: parent.verticalCenter }
							spacing: 8

							Text {
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: qsTr("Clone current")
								color: Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}

							Switch {
								id: cloneProfileSwitch
								objectName: "newProfileCloneSwitch"
								anchors.verticalCenter: parent.verticalCenter
								checked: true
								accessibleName: qsTr("Clone current")
								onToggled: val => checked = val
							}
						}
					}

					// Remote subscription form
					Column {
						visible: dialog.createMode === "url"
						width: parent.width
						spacing: 8

						Item {
							width: parent.width
							height: Theme.fieldHeight

							DialogField {
								id: createSubUrlField
								objectName: "createSubUrlField"
								anchors { left: parent.left; right: createSubNameField.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
								placeholderText: qsTr("https://example.com/ref.json")
								onEdited: dialog.createSubError = ""
								onAccepted: dialog.submitCreateProfile()
							}

							DialogField {
								id: createSubNameField
								objectName: "createSubNameField"
								width: Math.min(190, Math.round(parent.width * 0.24))
								anchors { right: createSubFileField.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
								placeholderText: qsTr("Display name (optional)")
								onAccepted: dialog.submitCreateProfile()
							}

							DialogField {
								id: createSubFileField
								objectName: "createSubFileField"
								width: Math.min(200, Math.round(parent.width * 0.24))
								anchors { right: parent.right; verticalCenter: parent.verticalCenter }
								placeholderText: qsTr("File name, e.g. team.json (optional)")
								onAccepted: dialog.submitCreateProfile()
							}
						}

						Flow {
							width: parent.width
							spacing: 10

							Row {
								height: Theme.fieldHeight
								spacing: 8

								Text {
									textFormat: Text.PlainText
									anchors.verticalCenter: parent.verticalCenter
									text: qsTr("Auto-update")
									color: Theme.textMuted
									font.pixelSize: Theme.smallFontSize
								}

								Switch {
									id: createSubAutoSwitch
									objectName: "createSubAutoSwitch"
									anchors.verticalCenter: parent.verticalCenter
									checked: true
									accessibleName: qsTr("Auto-update")
									onToggled: val => {
										checked = val
										dialog.createSubError = ""
									}
								}
							}

							Row {
								visible: createSubAutoSwitch.checked
								height: Theme.fieldHeight
								spacing: 4

								Repeater {
									model: dialog.intervalPresets

									CompactActionButton {
										required property int modelData
										anchors.verticalCenter: parent.verticalCenter
										horizontalPadding: 8
										text: dialog.formatIntervalPreset(modelData)
										active: createSubIntervalField.value === modelData
										onClicked: {
											createSubIntervalField.value = modelData
											createSubIntervalField.resetState()
											dialog.createSubError = ""
										}
									}
								}
							}

							Row {
								visible: createSubAutoSwitch.checked
								height: Math.max(Theme.fieldHeight, createSubIntervalField.implicitHeight)

								Text {
									textFormat: Text.PlainText
									anchors.verticalCenter: parent.verticalCenter
									text: qsTr("Interval (min)")
									color: Theme.textMuted
									font.pixelSize: Theme.smallFontSize
								}

								NumberField {
									id: createSubIntervalField
									objectName: "createSubIntervalField"
									width: 112
									anchors.verticalCenter: parent.verticalCenter
									value: dialog.defaultIntervalMinutes
									minimum: dialog.minIntervalMinutes
									step: 5
									suffix: qsTr("m")
									onValueModified: dialog.createSubError = ""
								}
							}

							Row {
								visible: createSubAutoSwitch.checked
								height: Theme.fieldHeight
								spacing: 8

								Text {
									textFormat: Text.PlainText
									anchors.verticalCenter: parent.verticalCenter
									text: qsTr("Update on startup")
									color: Theme.textMuted
									font.pixelSize: Theme.smallFontSize
								}

								Switch {
									id: createSubStartupSwitch
									objectName: "createSubStartupSwitch"
									anchors.verticalCenter: parent.verticalCenter
									checked: true
									accessibleName: qsTr("Update on startup")
									onToggled: val => checked = val
								}
							}
						}

						Text {
							id: createSubErrorText
							objectName: "createSubErrorText"
							textFormat: Text.PlainText
							visible: dialog.createSubError !== ""
							width: parent.width
							text: dialog.createSubError
							color: Theme.dangerText
							font.pixelSize: Theme.smallFontSize
							wrapMode: Text.Wrap
						}
					}
				}
			}

			// Inline Subscribe / Edit Subscription bar
			Rectangle {
				objectName: "configSubEditorBar"
				visible: dialog.editingSubscription
				width: parent.width
				height: visible ? editSubColumn.implicitHeight + 20 : 0
				color: Theme.codeBackground

				Rectangle { width: parent.width; height: 1; color: Theme.border }

				Column {
					id: editSubColumn
					x: Theme.dialogPadding
					y: 10
					width: parent.width - 2 * Theme.dialogPadding
					spacing: 8

					Text {
						visible: editSubUrlField.text.trim() !== dialog.selectedSubUrl
						textFormat: Text.PlainText
						width: parent.width
						text: qsTr("Only use trusted sources. Changing the URL replaces the file, without transferring local changes.")
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
						wrapMode: Text.Wrap
					}

					Item {
						width: parent.width
						height: Theme.fieldHeight

						DialogField {
							id: editSubUrlField
							objectName: "editSubUrlField"
							anchors { left: parent.left; right: editSubNameField.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
							placeholderText: qsTr("https://example.com/ref.json")
							onEdited: dialog.editSubError = ""
							onAccepted: dialog.submitEditSubscription()
						}

						DialogField {
							id: editSubNameField
							objectName: "editSubNameField"
							width: Math.min(200, Math.round(parent.width * 0.24))
							anchors { right: editSubBtns.left; rightMargin: 10; verticalCenter: parent.verticalCenter }
							placeholderText: qsTr("Display name (optional)")
							onAccepted: dialog.submitEditSubscription()
						}

						Row {
							id: editSubBtns
							anchors { right: parent.right; verticalCenter: parent.verticalCenter }
							spacing: 6

							DialogButton {
								small: true
								text: qsTr("Cancel")
								onClicked: dialog.editingSubscription = false
							}

							DialogButton {
								objectName: "confirmSaveSubButton"
								small: true
								kind: DialogButton.Primary
								enabled: !dialog.editor.busy
								text: qsTr("Save")
								onClicked: dialog.submitEditSubscription()
							}
						}
					}

					Flow {
						width: parent.width
						spacing: 10

						Row {
							height: Theme.fieldHeight
							spacing: 8

							Text {
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: qsTr("Auto-update")
								color: Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}

							Switch {
								id: editSubAutoSwitch
								objectName: "editSubAutoSwitch"
								anchors.verticalCenter: parent.verticalCenter
								checked: true
								accessibleName: qsTr("Auto-update")
								onToggled: val => {
									checked = val
									dialog.editSubError = ""
								}
							}
						}

						Row {
							visible: editSubAutoSwitch.checked
							height: Theme.fieldHeight
							spacing: 4

							Repeater {
								model: dialog.intervalPresets

								CompactActionButton {
									required property int modelData
									anchors.verticalCenter: parent.verticalCenter
									horizontalPadding: 8
									text: dialog.formatIntervalPreset(modelData)
									active: editSubIntervalField.value === modelData
									onClicked: {
										editSubIntervalField.value = modelData
										editSubIntervalField.resetState()
										dialog.editSubError = ""
									}
								}
							}
						}

						Row {
							visible: editSubAutoSwitch.checked
							height: Math.max(Theme.fieldHeight, editSubIntervalField.implicitHeight)

							Text {
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: qsTr("Interval (min)")
								color: Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}

							NumberField {
								id: editSubIntervalField
								objectName: "editSubIntervalField"
								width: 112
								anchors.verticalCenter: parent.verticalCenter
								value: dialog.defaultIntervalMinutes
								minimum: dialog.minIntervalMinutes
								step: 5
								suffix: qsTr("m")
								onValueModified: dialog.editSubError = ""
							}
						}

						Row {
							visible: editSubAutoSwitch.checked
							height: Theme.fieldHeight
							spacing: 8

							Text {
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: qsTr("Update on startup")
								color: Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}

							Switch {
								id: editSubStartupSwitch
								objectName: "editSubStartupSwitch"
								anchors.verticalCenter: parent.verticalCenter
								checked: true
								accessibleName: qsTr("Update on startup")
								onToggled: val => checked = val
							}
						}
					}

					Text {
						id: editSubErrorText
						objectName: "editSubErrorText"
						textFormat: Text.PlainText
						visible: dialog.editSubError !== ""
						width: parent.width
						text: dialog.editSubError
						color: Theme.dangerText
						font.pixelSize: Theme.smallFontSize
						wrapMode: Text.Wrap
					}
				}
			}

			// Inline Delete confirmation bar
			Rectangle {
				visible: dialog.confirmingDelete
				width: parent.width
				height: visible ? Math.max(50, deletePromptLabel.implicitHeight + 20) : 0
				color: Theme.errorSurface

				Rectangle { width: parent.width; height: 1; color: Theme.errorBorder }

				Item {
					anchors { fill: parent; leftMargin: Theme.dialogPadding; rightMargin: Theme.dialogPadding }

					Text {
						id: deletePromptLabel
						textFormat: Text.PlainText
						anchors { left: parent.left; right: delBarBtns.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
						text: dialog.isExternalProfile
							? qsTr("Remove external profile %1? Only its entry in profiles.json is removed; the source file on disk is kept.").arg(dialog.editor.selectedFile)
							: (dialog.editor.selectedFileActive
								? (dialog.editor.files.length > 1
									? qsTr("Delete active profile %1? Another profile will become active.").arg(dialog.editor.selectedFile)
									: qsTr("Delete active profile %1 and reset global configuration to defaults?").arg(dialog.editor.selectedFile))
								: qsTr("Delete profile %1?").arg(dialog.editor.selectedFile))
						color: Theme.dangerText
						font.pixelSize: Theme.smallFontSize
						wrapMode: Text.Wrap
					}

					Row {
						id: delBarBtns
						anchors { right: parent.right; verticalCenter: parent.verticalCenter }
						spacing: 6

						DialogButton {
							objectName: "confirmDeleteProfileButton"
							small: true
							kind: DialogButton.Danger
							text: dialog.isExternalProfile ? qsTr("Remove") : qsTr("Delete")
							onClicked: {
								dialog.confirmingDelete = false
								dialog.guardOrRun({ type: "delete", file: dialog.editor.selectedFile })
							}
						}

						DialogButton {
							small: true
							text: qsTr("Cancel")
							onClicked: dialog.confirmingDelete = false
						}
					}
				}
			}

			// Remote subscription status bar
			Rectangle {
				objectName: "configSubscriptionBar"
				visible: !dialog.editor.loading && dialog.isSubscribedProfile && !dialog.editingSubscription && !dialog.creatingNew
				width: parent.width
				height: visible ? subBarColumn.implicitHeight + 16 : 0
				color: Theme.codeBackground

				Rectangle { width: parent.width; height: 1; color: Theme.border }

				Column {
					id: subBarColumn
					x: Theme.dialogPadding
					y: 8
					width: parent.width - 2 * Theme.dialogPadding
					spacing: 6

					Item {
						id: subMainItem
						readonly property bool showTimestamp: dialog.subscriptionTimestampText !== ""
						readonly property bool showResetAll: !dialog.confirmingReset
						readonly property bool showUndoReset: dialog.editor.canUndoReset && !dialog.confirmingReset
						readonly property bool showRedoReset: dialog.editor.canRedoReset && !dialog.confirmingReset
						readonly property real metaLineHeight: Math.max(20, subGlobeIcon.height, subUrlLabel.implicitHeight,
							subScheduleBadge.height, showTimestamp ? subTimeLabel.implicitHeight : 0)
						readonly property real metaOtherWidth: subGlobeIcon.width + 8 + 8 + subScheduleBadge.implicitWidth
							+ (showTimestamp ? 8 + subTimeWrap.implicitWidth : 0)
						readonly property real requiredMetaWidth: metaOtherWidth + 80
						readonly property real resetGroupNaturalWidth: Math.ceil(
							subChangesButton.implicitWidth
							+ (showResetAll ? 6 + subResetAllButton.implicitWidth : 0)
							+ (showUndoReset ? 6 + subUndoResetButton.implicitWidth : 0)
							+ (showRedoReset ? 6 + subRedoResetButton.implicitWidth : 0))
						readonly property real editGroupNaturalWidth: Math.ceil(subEditButton.implicitWidth + 6 + subUnlinkButton.implicitWidth)
						readonly property real actionsNaturalWidth: resetGroupNaturalWidth + 6 + editGroupNaturalWidth
						readonly property bool stackActions: width < requiredMetaWidth + 10 + actionsNaturalWidth
						readonly property real hostSingleLineAvail: subMetaRow.width - metaOtherWidth

						width: parent.width
						implicitHeight: stackActions
							? (subMetaRow.implicitHeight + 6 + subActionsFlow.implicitHeight)
							: Math.max(28, subMetaRow.implicitHeight, subActionsFlow.implicitHeight)
						height: implicitHeight

						Flow {
							id: subMetaRow
							x: 0
							y: subMainItem.stackActions ? 0 : Math.round((subMainItem.height - implicitHeight) / 2)
							width: subMainItem.stackActions
								? subMainItem.width
								: Math.max(0, subMainItem.width - subMainItem.actionsNaturalWidth - 10)
							spacing: 8

							Item {
								id: subHostGroup
								width: subGlobeIcon.width + 8 + subUrlWrap.width
								height: subMainItem.metaLineHeight

								Icon {
									id: subGlobeIcon
									x: 0
									anchors.verticalCenter: parent.verticalCenter
									name: "globe"
									size: 16
									color: Theme.infoText
								}

								Item {
									id: subUrlWrap
									x: subGlobeIcon.width + 8
									anchors.verticalCenter: parent.verticalCenter
									width: Math.min(Math.ceil(subUrlLabel.implicitWidth),
										Math.floor(subMainItem.hostSingleLineAvail >= 80
											? subMainItem.hostSingleLineAvail
											: Math.max(0, subMetaRow.width - subGlobeIcon.width - 8)))
									height: subUrlLabel.implicitHeight

									Text {
										id: subUrlLabel
										objectName: "configSubscriptionHostLabel"
										textFormat: Text.PlainText
										width: parent.width
										text: dialog.selectedSubHost
										color: Theme.text
										font { family: Theme.monoFamily; pixelSize: Theme.smallFontSize }
										elide: Text.ElideRight
									}
								}
							}

							Item {
								width: subScheduleBadge.implicitWidth
								height: subMainItem.metaLineHeight

								Rectangle {
									id: subScheduleBadge
									anchors.verticalCenter: parent.verticalCenter
									implicitWidth: Math.ceil(subScheduleLabel.implicitWidth + 12)
									width: implicitWidth
									height: 20
									radius: 10
									color: Theme.surface
									border.color: Theme.border

									Text {
										id: subScheduleLabel
										textFormat: Text.PlainText
										anchors.centerIn: parent
										text: dialog.subscriptionScheduleText
										color: Theme.textMuted
										font.pixelSize: Theme.microFontSize
									}
								}
							}

							Item {
								id: subTimeWrap
								visible: subMainItem.showTimestamp
								implicitWidth: Math.ceil(subTimeLabel.implicitWidth)
								width: Math.min(implicitWidth, subMetaRow.width)
								height: subMainItem.metaLineHeight

								Text {
									id: subTimeLabel
									anchors.verticalCenter: parent.verticalCenter
									width: parent.width
									textFormat: Text.PlainText
									text: dialog.subscriptionTimestampText
									color: Theme.textMuted
									font.pixelSize: Theme.smallFontSize
									elide: Text.ElideRight
								}

								HoverHandler { id: subTimeHover }
								PlainToolTip {
									parent: subTimeLabel
									visible: subTimeHover.hovered && dialog.subscriptionTimestampFull !== ""
									text: dialog.subscriptionTimestampFull
									delay: 300
								}
							}
						}

						Flow {
							id: subActionsFlow
							width: Math.min(subMainItem.width, subMainItem.actionsNaturalWidth)
							x: Math.max(0, subMainItem.width - width)
							y: subMainItem.stackActions
								? (subMetaRow.implicitHeight + 6)
								: Math.round((subMainItem.height - implicitHeight) / 2)
							spacing: 6

							Flow {
								id: subResetGroup
								width: Math.min(subMainItem.resetGroupNaturalWidth, subActionsFlow.width)
								spacing: 6

								CompactActionButton {
									id: subChangesButton
									objectName: "configSubscriptionChangesButton"
									text: qsTr("Modified: %1").arg(dialog.changes.length)
									active: dialog.showChanges
									enabled: dialog.changes.length > 0
									onClicked: dialog.showChanges = !dialog.showChanges
								}
								CompactActionButton {
									id: subResetAllButton
									objectName: "configResetAllButton"
									visible: subMainItem.showResetAll
									text: qsTr("Reset all")
									enabled: dialog.canReset && (dialog.changes.length > 0 || dialog.effectiveDirty)
									onClicked: dialog.requestReset({}, true)
								}
								CompactActionButton {
									id: subUndoResetButton
									objectName: "configUndoResetButton"
									text: qsTr("Undo")
									visible: subMainItem.showUndoReset
									enabled: dialog.canReset
									onClicked: dialog.undoReset(false)
								}
								CompactActionButton {
									id: subRedoResetButton
									objectName: "configRedoResetButton"
									text: qsTr("Redo")
									visible: subMainItem.showRedoReset
									enabled: dialog.canReset
									onClicked: dialog.undoReset(true)
								}
							}

							Flow {
								id: subEditGroup
								width: Math.min(subMainItem.editGroupNaturalWidth, subActionsFlow.width)
								spacing: 6

								CompactActionButton {
									id: subEditButton
									objectName: "configSubscriptionEditButton"
									iconName: "pencil"
									text: qsTr("Edit")
									enabled: !dialog.editor.busy
									onClicked: dialog.guardOrRun({ type: "subscribe" })
								}

								CompactActionButton {
									id: subUnlinkButton
									objectName: "configSubscriptionUnlinkButton"
									danger: true
									text: qsTr("Unlink")
									enabled: !dialog.editor.busy
									onClicked: dialog.guardOrRun({ type: "unlinkSubscription", file: dialog.editor.selectedFile })
								}
							}
						}
					}

					Flow {
						id: subConfirmResetFlow
						visible: dialog.confirmingReset
						width: parent.width
						spacing: 6

						Text {
							textFormat: Text.PlainText
							text: qsTr("Replace the whole draft with the latest upstream version?")
							color: Theme.text
							font.pixelSize: Theme.smallFontSize
							width: Math.min(implicitWidth, parent.width)
							height: Math.max(28, implicitHeight)
							verticalAlignment: Text.AlignVCenter
							wrapMode: Text.Wrap
						}
						CompactActionButton {
							objectName: "configConfirmResetAllButton"
							text: qsTr("Reset all")
							enabled: dialog.canReset
							onClicked: dialog.requestReset({}, true)
						}
						CompactActionButton {
							text: qsTr("Cancel")
							onClicked: dialog.confirmingReset = false
						}
					}

					ListView {
						id: changesList
						objectName: "configSubscriptionChanges"
						visible: dialog.showChanges && dialog.changes.length > 0
						width: parent.width
						height: Math.min(3, count) * 30
						clip: true
						model: visible ? dialog.changes : []
						ScrollBar.vertical: ThemedScrollBar {}
						delegate: Item {
							id: changeRow
							required property int index
							required property var modelData
							width: changesList.width
							height: 30
							Text {
								anchors { left: parent.left; right: resetItem.left; rightMargin: 6; verticalCenter: parent.verticalCenter }
								textFormat: Text.PlainText
								text: {
									const change = changeRow.modelData
									const kind = change.kind === "removed" ? qsTr("Removed")
										: change.kind === "added" ? qsTr("Added") : qsTr("Modified")
									const label = change.path.length ? JSON.stringify(change.path) : "#" + (changeRow.index + 1)
									return kind + " — " + label
								}
								color: Theme.text
								font.pixelSize: Theme.smallFontSize
								elide: Text.ElideMiddle
							}
							CompactActionButton {
								id: resetItem
								objectName: "configResetChange" + changeRow.index
								anchors { right: parent.right; rightMargin: 10; verticalCenter: parent.verticalCenter }
								text: changeRow.modelData.blocked ? qsTr("Reset conflicts") : qsTr("Reset")
								enabled: dialog.canReset
								onClicked: dialog.requestReset(changeRow.modelData.target, false)
							}
						}
					}

					Row {
						objectName: "configSubscriptionErrorRow"
						visible: dialog.selectedSubError !== ""
						width: parent.width
						spacing: 6

						Icon {
							anchors.top: parent.top
							anchors.topMargin: 1
							name: "error"
							size: 16
							color: Theme.dangerText
						}

						Text {
							textFormat: Text.PlainText
							width: Math.max(0, parent.width - 22)
							text: dialog.selectedSubError
							color: Theme.dangerText
							font.pixelSize: Theme.smallFontSize
							wrapMode: Text.Wrap
						}
					}
				}
			}

			// Override & diagnostic banners
			Column {
				id: bannersColumn
				x: Theme.dialogPadding
				width: parent.width - 2 * Theme.dialogPadding
				topPadding: visibleChildren.length > 0 ? 4 : 0
				bottomPadding: visibleChildren.length > 0 ? 8 : 0
				spacing: 6

				StatusBanner {
					objectName: "configSubscriptionDraftBanner"
					visible: !dialog.editor.loading && dialog.isSubscribedProfile && dialog.effectiveDirty
					tone: "warn"
					message: qsTr("Unsaved — save to apply.")
				}

				StatusBanner {
					visible: dialog.editor.hasJsoncOverride
					tone: "warn"
					message: qsTr("ref.jsonc exists in this config directory and takes precedence over ref.json at runtime.")
				}

				StatusBanner {
					visible: dialog.editor.envConfigOverride !== ""
					tone: "warn"
					message: qsTr("Explicit environment config file active: %1").arg(dialog.editor.envConfigOverride)
				}

				StatusBanner {
					visible: dialog.editor.projectOverrides.length > 0
					tone: "info"
					message: qsTr("Project config files merged over global settings: %1").arg(dialog.editor.projectOverrides.join(", "))
				}

				StatusBanner {
					visible: dialog.canCreateSelected && !dialog.editor.loading
					tone: "info"
					message: qsTr("%1 does not exist on disk yet — click Save to create it.").arg(dialog.editor.selectedFile)
				}

				StatusBanner {
					objectName: "configParseErrorBanner"
					visible: dialog.editor.parseError !== ""
					tone: "error"
					message: qsTr("JSONC syntax error: %1").arg(dialog.editor.parseError)
				}

				StatusBanner {
					visible: dialog.editor.errorText !== "" && dialog.editor.errorText !== dialog.editor.parseError
					tone: "error"
					message: dialog.editor.errorText
				}

				StatusBanner {
					visible: dialog.editor.warnings.length > 0
					tone: "warn"
					message: dialog.editor.warnings.join("\n")
				}
			}

			Rectangle { width: parent.width; height: 1; color: Theme.border }
		}

		// ---- Main Body (Visual Two-Pane OR Raw JSONC) ----
		Item {
			id: mainWorkspace
			enabled: !dialog.editingSubscription && !dialog.creatingNew && !dialog.confirmingDelete
			anchors {
				top: topChrome.bottom
				left: parent.left
				right: parent.right
				bottom: bottomChrome.top
			}

			// Visual mode
			Item {
				visible: dialog.editor.mode === "visual"
				anchors.fill: parent

				// Left navigation rail
				Rectangle {
					id: leftRail
					width: 204
					height: parent.height
					color: Theme.surface

					Column {
						x: 10
						y: 12
						width: parent.width - 20
						spacing: 4

						Repeater {
							model: dialog.categories

							delegate: Rectangle {
								id: navRow
								required property var modelData
								objectName: "configCategory_" + modelData.id
								readonly property bool active: dialog.selectedCategory === modelData.id
								readonly property string countText: dialog.categoryBadge(modelData.id)

								width: parent.width
								height: 38
								radius: Theme.radiusSmall + 2
								color: active ? Theme.userBubble : (navHover.hovered ? Theme.surfaceHover : "transparent")
								border.width: active ? 1 : 0
								border.color: Theme.userBubbleBorder

								Icon {
									id: navIcon
									x: 10
									anchors.verticalCenter: parent.verticalCenter
									name: navRow.modelData.icon
									size: 16
									color: navRow.active ? Theme.accentText : Theme.textMuted
								}

								Text {
									textFormat: Text.PlainText
									anchors {
										left: navIcon.right
										leftMargin: 10
										right: navBadge.visible ? navBadge.left : parent.right
										rightMargin: 8
										verticalCenter: parent.verticalCenter
									}
									text: navRow.modelData.title
									color: navRow.active ? Theme.text : Theme.textMuted
									font { pixelSize: Theme.secondaryFontSize; bold: navRow.active }
									elide: Text.ElideRight
								}

								Rectangle {
									id: navBadge
									visible: navRow.countText !== ""
									anchors { right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
									width: Math.max(20, navBadgeLabel.implicitWidth + 10)
									height: 18
									radius: 9
									color: Theme.codeBackground
									border.color: Theme.border

									Text {
										id: navBadgeLabel
										textFormat: Text.PlainText
										anchors.centerIn: parent
										text: navRow.countText
										color: Theme.textMuted
										font.pixelSize: Theme.microFontSize
									}
								}

								HoverHandler { id: navHover; cursorShape: Qt.PointingHandCursor }
								TapHandler { onTapped: dialog.selectCategory(navRow.modelData.id) }
							}
						}
					}
				}

				Rectangle {
					id: railDivider
					x: leftRail.width
					width: 1
					height: parent.height
					color: Theme.border
				}

				Flickable {
					id: sectionScroller
					anchors {
						left: railDivider.right
						right: parent.right
						top: parent.top
						bottom: parent.bottom
					}
					contentWidth: width
					contentHeight: sectionLoader.implicitHeight + 36
					boundsBehavior: Flickable.StopAtBounds
					clip: true

					ScrollBar.vertical: ThemedScrollBar { scrollActive: sectionSmoothScroller.active }
					SmoothScroller {
						id: sectionSmoothScroller
						parent: sectionScroller
						target: sectionScroller
					}
					Loader {
						id: sectionLoader
						enabled: dialog.editor.canEdit && !dialog.editor.busy
						x: 22
						y: 18
						width: sectionScroller.width - 44
						sourceComponent: {
							switch (dialog.selectedCategory) {
							case "providers": return providersComp
							case "agents": return agentsComp
							case "permissions": return permissionsComp
							case "mcp": return mcpComp
							case "commands": return commandsComp
							default: return generalComp
							}
						}
					}
				}
			}

			// Raw JSONC mode
			Rectangle {
				visible: dialog.editor.mode === "json"
				anchors.fill: parent
				color: Theme.codeBackground

				Row {
					id: previewBar
					visible: dialog.showingPreview
					x: Theme.dialogPadding
					spacing: 10
					Text {
						anchors.verticalCenter: parent.verticalCenter
						textFormat: Text.PlainText
						text: qsTr("Indented preview (read-only)")
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
					}
					DialogButton {
						objectName: "configEditOriginalButton"
						text: qsTr("Edit original")
						small: true
						activeFocusOnTab: true
						onClicked: dialog.editOriginal()
						Keys.onPressed: event => {
							if (event.key === Qt.Key_Return || event.key === Qt.Key_Enter || event.key === Qt.Key_Space) {
								dialog.editOriginal()
								event.accepted = true
							}
						}
					}
				}

				Instantiator {
					active: panel.shown && jsonScroller.visible
						&& dialog.editor.rawText.length <= TextEditSupport.maxHighlightChars
						&& (dialog.showingPreview ? dialog.previewText.length : dialog.lastEditorText.length)
							<= TextEditSupport.maxHighlightChars
					delegate: SyntaxHighlighter {
						textEdit: dialog.activeTextEdit
						definition: "JSON"
						theme: Theme.syntaxTheme
					}
				}

				Flickable {
					id: jsonScroller
					anchors.fill: parent
					anchors.topMargin: previewBar.visible ? previewBar.height : 0
					contentWidth: Math.max(width, gutterBox.width + dialog.activeTextEdit.contentWidth + 32)
					contentHeight: Math.max(height, dialog.activeTextEdit.contentHeight + 28)
					boundsBehavior: Flickable.StopAtBounds
					clip: true

					ScrollBar.vertical: ThemedScrollBar { scrollActive: jsonSmoothScroller.active }
					ScrollBar.horizontal: ThemedScrollBar { orientation: Qt.Horizontal }
					SmoothScroller {
						id: jsonSmoothScroller
						parent: jsonScroller
						target: jsonScroller
					}
					Rectangle {
						id: gutterBox
						width: Math.max(44, lineNumText.implicitWidth + 20)
						height: Math.max(jsonScroller.height, jsonScroller.contentHeight)
						color: Theme.surface

						Text {
							id: lineNumText
							textFormat: Text.PlainText
							x: 8
							y: 14
							width: parent.width - 18
							horizontalAlignment: Text.AlignRight
							text: dialog.lineNumbersText
							color: Theme.textMuted
							font { family: Theme.monoFamily; pixelSize: Theme.codeFontSize }
						}

						Rectangle {
							anchors { right: parent.right; top: parent.top; bottom: parent.bottom }
							width: 1
							color: Theme.border
						}
					}

					TextEdit {
						id: previewEditor
						objectName: "configJsonPreview"
						visible: dialog.showingPreview
						text: dialog.previewText
						readOnly: true
						textFormat: TextEdit.PlainText
						x: gutterBox.width + 14
						y: 14
						width: Math.max(jsonScroller.width - gutterBox.width - 28, contentWidth + 16)
						height: Math.max(jsonScroller.height - 28, contentHeight)
						selectByMouse: true
						wrapMode: TextEdit.NoWrap
						tabStopDistance: 16
						color: Theme.text
						selectionColor: Theme.selection
						selectedTextColor: Theme.text
						font { family: Theme.monoFamily; pixelSize: Theme.codeFontSize }
						Accessible.name: qsTr("Indented preview (read-only)")
					}

					TextEdit {
						id: rawEditor
						objectName: "configRawJsonEditor"
						visible: !dialog.showingPreview
						enabled: visible && !dialog.editor.busy
						readOnly: !dialog.editor.canEdit
						textFormat: TextEdit.PlainText
						x: gutterBox.width + 14
						y: 14
						width: Math.max(jsonScroller.width - gutterBox.width - 28, contentWidth + 16)
						height: Math.max(jsonScroller.height - 28, contentHeight)
						selectByMouse: true
						wrapMode: TextEdit.NoWrap
						tabStopDistance: 16
						color: Theme.text
						selectionColor: Theme.selection
						selectedTextColor: Theme.text
						font { family: Theme.monoFamily; pixelSize: Theme.codeFontSize }
						Accessible.name: qsTr("Raw JSONC configuration")
						onTextChanged: {
							if (!dialog.rawMutating && dialog.editor.mode === "json" && !dialog.showingPreview
									&& text !== dialog.lastEditorText) {
								dialog.lastEditorText = text
								dialog.rawMutating = true
								dialog.editor.setRawText(text === dialog.syncedText ? dialog.syncedRaw : text)
								dialog.rawMutating = false
							}
						}
						Keys.onPressed: event => {
							if (event.matches(StandardKey.Undo) && dialog.editor.canUndoReset && dialog.canReset) {
								dialog.undoReset(false)
								event.accepted = true
							} else if (event.matches(StandardKey.Redo) && dialog.editor.canRedoReset && dialog.canReset) {
								dialog.undoReset(true)
								event.accepted = true
							}
						}
						Keys.onTabPressed: event => {
							if (rawEditor.readOnly || dialog.showingPreview || dialog.editor.mode !== "json")
								return
							rawEditor.insert(rawEditor.cursorPosition, "  ")
							event.accepted = true
						}
					}
				}
			}
		}

		// ---- Bottom Dirty Confirmation + Footer ----
		Column {
			id: bottomChrome
			anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
			spacing: 0

			// Unsaved changes guard bar
			Rectangle {
				objectName: "configDirtyConfirmBar"
				visible: Boolean(dialog.pendingDirtyAction)
				width: parent.width
				height: visible ? 50 : 0
				color: Theme.warningSurface

				Rectangle { width: parent.width; height: 1; color: Theme.warningBorder }

				Item {
					anchors { fill: parent; leftMargin: Theme.dialogPadding; rightMargin: Theme.dialogPadding }

					Text {
						textFormat: Text.PlainText
						anchors { left: parent.left; right: dirtyActionBtns.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
						text: qsTr("Unsaved changes in %1.").arg(dialog.editor.selectedFile)
						color: Theme.warningText
						font { pixelSize: Theme.smallFontSize; bold: true }
						elide: Text.ElideRight
					}

					Row {
						id: dirtyActionBtns
						anchors { right: parent.right; verticalCenter: parent.verticalCenter }
						spacing: 6

						DialogButton {
							small: true
							text: qsTr("Cancel")
							onClicked: dialog.pendingDirtyAction = null
						}

						DialogButton {
							objectName: "configDirtyDiscardButton"
							small: true
							kind: DialogButton.Danger
							text: qsTr("Discard & Continue")
							onClicked: {
								const act = dialog.pendingDirtyAction
								dialog.pendingDirtyAction = null
								focusSink.forceActiveFocus()
								dialog.editor.discard()
								dialog.executeAction(act)
							}
						}

						DialogButton {
							objectName: "configDirtySaveButton"
							small: true
							kind: DialogButton.Primary
							enabled: dialog.canSave
							text: qsTr("Save & Continue")
							onClicked: {
								const act = dialog.pendingDirtyAction
								const before = saveFlow.attempt
								dialog.pendingDirtyAction = null
								if (act && before === saveFlow.attempt && !dialog.pendingDirtyAction)
									saveFlow.start(act)
							}
						}
					}
				}
			}

			Rectangle { width: parent.width; height: 1; color: Theme.border }

			// Footer bar
			Item {
				width: parent.width
				height: 58

				Row {
					anchors { left: parent.left; leftMargin: Theme.dialogPadding; verticalCenter: parent.verticalCenter }
					spacing: 10

					KeyChips {
						anchors.verticalCenter: parent.verticalCenter
						keys: ["Ctrl+S"]
					}

					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: {
							if (dialog.editor.saving)
								return qsTr("Saving…")
							if (dialog.editor.loading)
								return qsTr("Loading…")
							if (dialog.hasBlockingError && dialog.editor.mode === "visual")
								return qsTr("Fix highlighted validation errors before saving")
							if (dialog.effectiveDirty)
								return qsTr("Modified — save to disk (click Reload to apply)")
							return qsTr("Save writes to disk — click Reload to apply")
						}
						color: (dialog.hasBlockingError && dialog.editor.mode === "visual") ? Theme.dangerText : Theme.textMuted
						font.pixelSize: Theme.smallFontSize
					}
				}

				Row {
					anchors { right: parent.right; rightMargin: Theme.dialogPadding; verticalCenter: parent.verticalCenter }
					spacing: 10

					DialogButton {
						objectName: "configDiscardButton"
						text: qsTr("Discard")
						enabled: dialog.effectiveDirty && !dialog.editor.busy
						onClicked: {
							dialog.pendingDirtyAction = null
							focusSink.forceActiveFocus()
							dialog.editor.discard()
						}
					}

					DialogButton {
						objectName: "configSaveButton"
						kind: DialogButton.Primary
						text: dialog.editor.saving ? qsTr("Saving…") : qsTr("Save")
						enabled: dialog.canSave
						onClicked: dialog.triggerSave()
					}
				}
			}
		}
	}
}
