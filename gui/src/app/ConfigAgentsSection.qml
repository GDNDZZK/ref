pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Visual editor section 3: Built-in agent overrides (`build`, `plan`, `general`, `explore`,
// `compaction`) and custom agents (`agent.<name>`).
Column {
	id: section
	objectName: "configAgentsSection"

	required property ConfigEditorController editor
	property bool mutating: false
	// Structural edits are queued only during this synchronous flush. No delegate
	// may disappear while another card still owns an uncommitted row.
	property bool flushing: false
	property var structuralEdits: []
	property var customAgentKeys: []
	property var modelOpts: []
	property var expandedMap: ({})
	property int cardsRevision: 0

	readonly property var builtinAgents: [
		{ name: "build", summary: qsTr("Default agent with full tool access and session spawning.") },
		{ name: "plan", summary: qsTr("Analysis and planning (Markdown .md edits only, delete denied, bash asks).") },
		{ name: "general", summary: qsTr("Multi-step tasks in an independent session.") },
		{ name: "explore", summary: qsTr("Fast, read-only codebase exploration.") },
		{ name: "ref", summary: qsTr("Self-configuration assistant for ref, skills, and MCP servers.") },
		{ name: "compaction", summary: qsTr("Hidden summarizer used during context compaction.") }
	]
	readonly property var builtinNames: ["build", "plan", "general", "explore", "ref", "compaction"]

	readonly property bool hasValidationError: {
		if (cardsRevision < 0 || customAgentKeys.length < 0)
			return false
		if (newAgentField.hasError)
			return true
		for (let i = 0; i < builtinRepeater.count; ++i) {
			const c = builtinRepeater.itemAt(i) as AgentCard
			if (c && c.hasValidationError)
				return true
		}
		for (let i = 0; i < customRepeater.count; ++i) {
			const c = customRepeater.itemAt(i) as AgentCard
			if (c && c.hasValidationError)
				return true
		}
		return false
	}

	readonly property bool hasPendingChanges: {
		if (cardsRevision < 0 || customAgentKeys.length < 0)
			return false
		if (newAgentField.text.trim() !== "")
			return true
		for (let i = 0; i < builtinRepeater.count; ++i) {
			const c = builtinRepeater.itemAt(i) as AgentCard
			if (c && c.hasPendingChanges)
				return true
		}
		for (let i = 0; i < customRepeater.count; ++i) {
			const c = customRepeater.itemAt(i) as AgentCard
			if (c && c.hasPendingChanges)
				return true
		}
		return false
	}

	function sameKeys(a, b) {
		if (a.length !== b.length)
			return false
		for (let i = 0; i < a.length; ++i) {
			if (a[i] !== b[i])
				return false
		}
		return true
	}

	function syncSection() {
		modelOpts = editor.modelOptions()
		const all = editor.keysAt(["agent"])
		const custom = all.filter(k => !builtinNames.includes(k))
		if (!sameKeys(customAgentKeys, custom))
			customAgentKeys = custom
	}

	function isExpanded(key) {
		return Boolean(expandedMap[key])
	}

	function setExpanded(key, open) {
		const next = Object.assign({}, expandedMap)
		next[key] = open
		expandedMap = next
	}

	function renameCustomExpanded(oldName, newName) {
		const oldKey = "custom:" + oldName
		const newKey = "custom:" + newName
		const next = Object.assign({}, expandedMap)
		const wasOpen = Boolean(next[oldKey])
		delete next[oldKey]
		next[newKey] = wasOpen
		expandedMap = next
	}

	function addCustomAgent() {
		if (!flushing && newAgentField.text.trim() !== "")
			return commitPending()
		const name = newAgentField.text.trim()
		if (name === "") {
			newAgentField.errorText = qsTr("Enter an agent name.")
			return false
		}
		if (builtinNames.includes(name)) {
			newAgentField.errorText = qsTr("\"%1\" is a built-in agent — customize it above.").arg(name)
			return false
		}
		if (editor.keysAt(["agent"]).includes(name)) {
			newAgentField.errorText = qsTr("Agent \"%1\" already exists.").arg(name)
			return false
		}
		newAgentField.errorText = ""
		newAgentField.text = ""
		setExpanded("custom:" + name, true)
		editor.setValueAt(["agent", name], {
			description: "",
			prompt: ""
		})
		return true
	}

	function commitPending() {
		if (flushing || hasValidationError)
			return false
		flushing = true
		let complete = false
		try {
			for (let i = 0; i < builtinRepeater.count; ++i) {
				const c = builtinRepeater.itemAt(i) as AgentCard
				if (!c || !c.commitPending())
					return false
			}
			for (let i = 0; i < customRepeater.count; ++i) {
				const c = customRepeater.itemAt(i) as AgentCard
				if (!c || !c.commitPending())
					return false
			}
			if (hasValidationError)
				return false
			if (newAgentField.text.trim() !== "")
				structuralEdits.push({ field: newAgentField, apply: () => section.addCustomAgent() })
			const names = new Set(Fields.toArray(editor.keysAt(["agent"])))
			for (const edit of structuralEdits) {
				const name = edit.field.text.trim()
				if (builtinNames.includes(name) || names.has(name)) {
					edit.field.errorText = qsTranslate("KeyValueEditor", "Duplicate key.")
					return false
				}
				names.add(name)
			}
			for (const edit of structuralEdits) {
				if (!edit.apply())
					return false
			}
			complete = true
		} finally {
			flushing = false
			structuralEdits = []
			if (complete)
				resetSubEditors()
		}
		return !hasValidationError && !hasPendingChanges
	}

	function resetSubEditors() {
		newAgentField.text = ""
		newAgentField.errorText = ""
		for (let i = 0; i < builtinRepeater.count; ++i) {
			const c = builtinRepeater.itemAt(i) as AgentCard
			if (c)
				c.resetCardState()
		}
		for (let i = 0; i < customRepeater.count; ++i) {
			const c = customRepeater.itemAt(i) as AgentCard
			if (c)
				c.resetCardState()
		}
		syncSection()
	}

	width: parent ? parent.width : 560
	spacing: 10

	Component.onCompleted: syncSection()

	Connections {
		target: section.editor
		function onParsedChanged() { if (!section.flushing) section.syncSection() }
	}

	Connections {
		target: Workspace.config
		function onChanged() { section.modelOpts = section.editor.modelOptions() }
	}

	component AgentCard: Rectangle {
		id: card
		required property string agentName
		required property bool isBuiltin
		property string builtinSummary: ""
		readonly property string expandKey: (isBuiltin ? "builtin:" : "custom:") + agentName
		readonly property bool expanded: section.isExpanded(expandKey)
		readonly property bool customized: section.editor.revision >= 0 && section.editor.contains(["agent", agentName])
		property bool cardMutating: false
		// "inherit" | "number" | "map"
		property string delayMode: "inherit"
		property var variantOpts: []

		readonly property string pendingRenameTarget: isBuiltin || renameInput.text === agentName ? "" : renameInput.text.trim()
		readonly property bool hasValidationError: (!isBuiltin && renameInput.hasError)
			|| colorPicker.hasValidationError
			|| tempField.hasValidationError
			|| topPField.hasValidationError
			|| optionsEditor.hasValidationError
			|| agentPermEditor.hasValidationError
			|| (delayMode === "number" && agentDelayNumber.hasValidationError)
			|| (delayMode === "map" && agentDelayMap.hasValidationError)
		readonly property bool hasPendingChanges: (!isBuiltin && pendingRenameTarget !== "" && pendingRenameTarget !== agentName)
			|| colorPicker.hasUncommittedEdit
			|| tempField.hasUncommittedEdit
			|| topPField.hasUncommittedEdit
			|| optionsEditor.hasUncommittedEdit
			|| agentPermEditor.hasUncommittedEdit
			|| (delayMode === "number" && agentDelayNumber.hasUncommittedEdit)
			|| (delayMode === "map" && agentDelayMap.hasUncommittedEdit)

		function refreshVariantOptions() {
			variantOpts = section.editor.variantOptions(modelSelect.value)
		}

		function cardMutate(fn) {
			cardMutating = true
			section.mutating = true
			fn()
			section.mutating = false
			cardMutating = false
		}

		function strField(key) {
			const v = section.editor.valueAt(["agent", agentName, key])
			return typeof v === "string" ? v : ""
		}

		function numField(key) {
			const v = section.editor.valueAt(["agent", agentName, key])
			return typeof v === "number" && Number.isFinite(v) ? v : undefined
		}

		function boolField(key, fallback) {
			return section.editor.boolAt(["agent", agentName, key], fallback)
		}

		function boolFieldWithAlias(primaryKey, aliasKey, fallback) {
			return section.editor.boolAt(["agent", agentName, primaryKey],
				section.editor.boolAt(["agent", agentName, aliasKey], fallback))
		}

		function setAgentStringField(key, val) {
			if (val === "")
				section.editor.removeAt(["agent", agentName, key], isBuiltin)
			else
				section.editor.setValueAt(["agent", agentName, key], val)
		}

		function syncCard() {
			if (!isBuiltin) {
				renameInput.text = agentName
				renameInput.errorText = ""
			}
			descField.text = strField("description")
			displayDescField.text = strField("display_description")
			modeSelect.value = strField("mode")
			modelSelect.value = strField("model")
			variantSelect.value = strField("variant")
			refreshVariantOptions()
			colorPicker.value = strField("color")
			tempField.value = numField("temperature")
			topPField.value = numField("top_p")
			promptField.text = strField("prompt")

			optionsEditor.loadFromEntries(section.editor.orderedEntriesAt(["agent", agentName, "options"]))
			agentPermEditor.loadFromValue(section.editor.permissionAt(["agent", agentName, "permission"]))

			const rawDelay = section.editor.valueAt(["agent", agentName, "delay"])
			if (rawDelay === undefined || rawDelay === null) {
				delayMode = "inherit"
				agentDelayNumber.value = undefined
				agentDelayMap.loadFromEntries([])
			} else if (typeof rawDelay === "number" && Number.isFinite(rawDelay)) {
				delayMode = "number"
				agentDelayNumber.value = rawDelay
				agentDelayMap.loadFromEntries([])
			} else if (typeof rawDelay === "object" && !Fields.isArray(rawDelay)) {
				delayMode = "map"
				agentDelayNumber.value = undefined
				agentDelayMap.loadFromEntries(section.editor.orderedEntriesAt(["agent", agentName, "delay"]))
			} else {
				delayMode = "inherit"
				agentDelayNumber.value = undefined
				agentDelayMap.loadFromEntries([])
			}
		}

		function validateRenameLive() {
			if (isBuiltin)
				return
			const target = renameInput.text.trim()
			if (target === "" || target === agentName) {
				renameInput.errorText = ""
				return
			}
			if (section.builtinNames.includes(target)) {
				renameInput.errorText = qsTr("\"%1\" is a built-in agent — customize it above.").arg(target)
				return
			}
			if (section.editor.keysAt(["agent"]).includes(target)) {
				renameInput.errorText = qsTr("Agent \"%1\" already exists.").arg(target)
				return
			}
			renameInput.errorText = ""
		}

		function commitRename() {
			if (isBuiltin)
				return true
			const target = renameInput.text.trim()
			if (target === "" || target === agentName) {
				renameInput.text = agentName
				renameInput.errorText = ""
				return true
			}
			if (section.builtinNames.includes(target)) {
				renameInput.errorText = qsTr("\"%1\" is a built-in agent — customize it above.").arg(target)
				return false
			}
			if (section.editor.keysAt(["agent"]).includes(target)) {
				renameInput.errorText = qsTr("Agent \"%1\" already exists.").arg(target)
				return false
			}
			renameInput.errorText = ""
			section.renameCustomExpanded(agentName, target)
			return section.editor.renameKeyAt(["agent"], agentName, target)
		}

		function commitPending() {
			const trimmedDesc = descField.text.trim()
			if (descField.text !== trimmedDesc) {
				descField.text = trimmedDesc
				cardMutate(() => setAgentStringField("description", trimmedDesc))
			}
			const trimmedDisplay = displayDescField.text.trim()
			if (displayDescField.text !== trimmedDisplay) {
				displayDescField.text = trimmedDisplay
				cardMutate(() => setAgentStringField("display_description", trimmedDisplay))
			}
			if (!optionsEditor.commitPending() || !agentPermEditor.commitPending())
				return false
			if (delayMode === "map" && !agentDelayMap.commitPending())
				return false
			if (hasValidationError)
				return false
			if (pendingRenameTarget !== "" && pendingRenameTarget !== agentName)
				section.structuralEdits.push({ field: renameInput, apply: () => card.commitRename() })
			return true
		}

		function resetCardState() {
			colorPicker.resetState()
			tempField.resetState()
			topPField.resetState()
			optionsEditor.resetState()
			agentPermEditor.resetState()
			agentDelayNumber.resetState()
			agentDelayMap.resetState()
			syncCard()
		}

		function resetKey(key) {
			section.forceActiveFocus()
			section.editor.removeAt(["agent", agentName, key], isBuiltin)
		}

		function resetKeyAndAlias(primaryKey, aliasKey) {
			section.forceActiveFocus()
			section.editor.removeAt(["agent", agentName, aliasKey], false)
			section.editor.removeAt(["agent", agentName, primaryKey], isBuiltin)
			if (!section.editor.selectedFileSubscribed && isBuiltin && section.editor.keysAt(["agent", agentName]).length === 0)
				section.editor.removeAt(["agent", agentName], true)
		}

		width: section.width
		implicitHeight: headerRow.height + (expanded ? bodyCol.implicitHeight + 16 : 0)
		radius: Theme.radius
		color: Theme.background
		border.color: Theme.border
		clip: true

		Component.onCompleted: syncCard()

		Connections {
			target: section.editor
			function onParsedChanged() {
				if (section.flushing || card.hasPendingChanges || card.hasValidationError)
					return
				if (!card.cardMutating)
					card.syncCard()
				else
					card.refreshVariantOptions()
			}
		}

		Connections {
			target: Workspace.config
			function onChanged() { card.refreshVariantOptions() }
		}

		Item {
			id: headerRow
			width: parent.width
			height: 46

			Item {
				anchors { left: parent.left; right: trailingActions.left; top: parent.top; bottom: parent.bottom }

				Chevron {
					id: chev
					x: 14
					anchors.verticalCenter: parent.verticalCenter
					rotation: card.expanded ? 90 : 0
					color: Theme.textMuted
					Behavior on rotation { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
				}

				Rectangle {
					id: dot
					anchors { left: chev.right; leftMargin: 10; verticalCenter: parent.verticalCenter }
					width: 10
					height: 10
					radius: 5
					color: section.editor.revision >= 0 ? Theme.agentColorByName(Workspace.config.agents, card.agentName, card.strField("color") || undefined) : Theme.text
				}

				Text {
					id: nameText
					textFormat: Text.PlainText
					anchors { left: dot.right; leftMargin: 8; verticalCenter: parent.verticalCenter }
					text: card.agentName
					color: Theme.text
					font { family: Theme.monoFamily; pixelSize: Theme.secondaryFontSize; bold: true }
				}

				Rectangle {
					id: customBadge
					readonly property var resetGroup: section.editor.selectedFileSubscribed && section.editor.draftSerial >= 0
						? section.editor.resetGroup(["agent", card.agentName]) : null
					visible: card.isBuiltin && (resetGroup ? resetGroup.available : card.customized)
					anchors { left: nameText.right; leftMargin: 8; verticalCenter: parent.verticalCenter }
					width: customBadgeText.implicitWidth + 12
					height: 20
					radius: 4
					color: Theme.userBubble
					border.color: Theme.userBubbleBorder

					Text {
						id: customBadgeText
						textFormat: Text.PlainText
						anchors.centerIn: parent
						text: qsTr("Customized")
						color: Theme.accentText
						font.pixelSize: Theme.microFontSize
					}
				}

				Text {
					textFormat: Text.PlainText
					anchors {
						left: customBadge.visible ? customBadge.right : nameText.right
						leftMargin: 10
						right: parent.right
						rightMargin: 8
						verticalCenter: parent.verticalCenter
					}
					text: {
						if (section.editor.revision < 0)
							return ""
						const shown = card.strField("display_description")
						if (shown.trim() !== "")
							return shown
						const d = card.strField("description")
						return d !== "" ? d : card.builtinSummary
					}
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
					elide: Text.ElideRight
				}

				HoverHandler { cursorShape: Qt.PointingHandCursor }
				TapHandler { onTapped: section.setExpanded(card.expandKey, !card.expanded) }
			}

			Row {
				id: trailingActions
				anchors { right: parent.right; rightMargin: 10; verticalCenter: parent.verticalCenter }
				spacing: 6

				TextButton {
					readonly property var resetGroup: section.editor.selectedFileSubscribed && section.editor.draftSerial >= 0
						? section.editor.resetGroup(["agent", card.agentName]) : null
					visible: card.isBuiltin && (resetGroup ? resetGroup.available : card.customized)
					anchors.verticalCenter: parent.verticalCenter
					text: qsTr("Reset override")
					onClicked: {
						if (resetGroup) {
							section.editor.overrideResetRequested(resetGroup)
							return
						}
						section.forceActiveFocus()
						section.editor.removeAt(["agent", card.agentName])
						card.resetCardState()
					}
				}

				IconButton {
					visible: !card.isBuiltin
					anchors.verticalCenter: parent.verticalCenter
					buttonSize: 28
					iconName: "trash"
					iconSize: 16
					tooltipText: qsTr("Delete agent")
					Accessible.name: qsTr("Delete agent")
					onClicked: section.editor.removeAt(["agent", card.agentName])
				}
			}
		}

		Column {
			id: bodyCol
			visible: card.expanded
			y: headerRow.height
			x: 14
			width: parent.width - 28
			spacing: 4

			Rectangle { width: parent.width; height: 1; color: Theme.border }

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName]]
				visible: !card.isBuiltin
				label: qsTr("Agent name")
				showDivider: true

				Row {
					width: parent.width
					spacing: 6

					DialogField {
						id: renameInput
						objectName: "agentRenameField_" + card.agentName
						width: parent.width - renameBtn.width - 6
						placeholderText: qsTr("Agent name")
						onEdited: card.validateRenameLive()
						onAccepted: section.commitPending()
						onEditingFinished: { if (!section.flushing && card.hasPendingChanges) section.commitPending() }
					}

					DialogButton {
						id: renameBtn
						text: qsTr("Rename")
						enabled: card.pendingRenameTarget !== ""
							&& card.pendingRenameTarget !== card.agentName
							&& !renameInput.hasError
						onClicked: section.commitPending()
					}
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "description"]]
				label: qsTr("Description")
				badge: "description"
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "description"])
				onResetClicked: card.resetKey("description")

				DialogField {
					id: descField
					width: parent.width
					placeholderText: card.isBuiltin ? card.builtinSummary : qsTr("Shown in agent picker and spawn descriptions")
					onEdited: card.cardMutate(() => card.setAgentStringField("description", text.trim() === "" ? "" : text))
					onEditingFinished: {
						const trimmed = text.trim()
						if (text !== trimmed)
							text = trimmed
						card.cardMutate(() => card.setAgentStringField("description", trimmed))
					}
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "display_description"]]
				label: qsTr("Display description")
				description: qsTr("Shown in agent lists instead of Description. Models always receive Description.")
				badge: "display_description"
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "display_description"])
				onResetClicked: card.resetKey("display_description")

				DialogField {
					id: displayDescField
					objectName: "agentDisplayDescField_" + card.agentName
					width: parent.width
					onEdited: card.cardMutate(() => card.setAgentStringField("display_description", text.trim() === "" ? "" : text))
					onEditingFinished: {
						const trimmed = text.trim()
						if (text !== trimmed)
							text = trimmed
						card.cardMutate(() => card.setAgentStringField("display_description", trimmed))
					}
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "model"]]
				label: qsTr("Default model")
				badge: "model"
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "model"])
				onResetClicked: {
					card.resetKey("model")
					modelSelect.value = ""
					card.refreshVariantOptions()
				}

				SelectField {
					id: modelSelect
					width: parent.width
					editable: true
					clearable: true
					options: section.modelOpts
					placeholderText: qsTr("Inherit top-level model")
					onValueChanged: card.refreshVariantOptions()
					onActivated: val => card.cardMutate(() => card.setAgentStringField("model", val))
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "variant"]]
				label: qsTr("Default variant")
				badge: "variant"
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "variant"])
				onResetClicked: {
					card.resetKey("variant")
					variantSelect.value = ""
				}

				SelectField {
					id: variantSelect
					objectName: "agentVariantSelect_" + card.agentName
					width: parent.width
					editable: true
					clearable: true
					options: card.variantOpts
					placeholderText: qsTr("Default")
					onActivated: val => card.cardMutate(() => card.setAgentStringField("variant", val.trim()))
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "mode"]]
				label: qsTr("Mode")
				badge: "mode"
				description: qsTr("opencode compatibility mode (primary, subagent, all).")
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "mode"])
				onResetClicked: card.resetKey("mode")

				SelectField {
					id: modeSelect
					width: parent.width
					clearable: true
					options: [
						{ label: qsTr("Default"), value: "" },
						{ label: "primary", value: "primary" },
						{ label: "subagent", value: "subagent" },
						{ label: "all", value: "all" }
					]
					placeholderText: qsTr("Default")
					onActivated: val => card.cardMutate(() => card.setAgentStringField("mode", val))
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "color"]]
				label: qsTr("Badge color")
				badge: "color"
				stacked: true
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "color"])
				onResetClicked: {
					card.resetKey("color")
					colorPicker.resetState()
				}

				ColorSwatchPicker {
					id: colorPicker
					objectName: "agentColorPicker_" + card.agentName
					onValueModified: val => card.cardMutate(() => card.setAgentStringField("color", val))
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "creatable"]]
				label: qsTr("Creatable by peers")
				badge: "creatable"
				description: qsTr("Allow other sessions to create sessions with this agent.")
				controlWidth: 0
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "creatable"])
				onResetClicked: card.resetKey("creatable")

				Switch {
					accessibleName: qsTr("Creatable by peers")
					checked: section.editor.revision >= 0 && card.boolField("creatable", card.agentName !== "compaction")
					onToggled: val => card.cardMutate(() => section.editor.setValueAt(["agent", card.agentName, "creatable"], val))
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "can_spawn"], ["agent", card.agentName, "spawn"]]
				label: qsTr("Can spawn sessions")
				badge: "can_spawn"
				description: qsTr("Grants create_session, resume_session, and close_session tools.")
				controlWidth: 0
				showDivider: true
				showReset: section.editor.revision >= 0 && (section.editor.contains(["agent", card.agentName, "can_spawn"]) || section.editor.contains(["agent", card.agentName, "spawn"]))
				onResetClicked: card.resetKeyAndAlias("can_spawn", "spawn")

				Switch {
					objectName: "agentCanSpawnSwitch_" + card.agentName
					accessibleName: qsTr("Can spawn sessions")
					checked: section.editor.revision >= 0 && card.boolFieldWithAlias("can_spawn", "spawn", card.agentName === "build")
					onToggled: val => card.cardMutate(() => {
						section.editor.removeAt(["agent", card.agentName, "spawn"], false)
						section.editor.setValueAt(["agent", card.agentName, "can_spawn"], val)
					})
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "hidden"]]
				label: qsTr("Hidden")
				badge: "hidden"
				description: qsTr("Hide from agent picker and peer session lists.")
				controlWidth: 0
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "hidden"])
				onResetClicked: card.resetKey("hidden")

				Switch {
					accessibleName: qsTr("Hidden")
					checked: section.editor.revision >= 0 && card.boolField("hidden", card.agentName === "compaction")
					onToggled: val => card.cardMutate(() => section.editor.setValueAt(["agent", card.agentName, "hidden"], val))
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "disable"], ["agent", card.agentName, "disabled"]]
				label: qsTr("Disable agent")
				badge: "disable"
				description: qsTr("Remove this agent from runtime availability.")
				controlWidth: 0
				showDivider: true
				showReset: section.editor.revision >= 0 && (section.editor.contains(["agent", card.agentName, "disable"]) || section.editor.contains(["agent", card.agentName, "disabled"]))
				onResetClicked: card.resetKeyAndAlias("disable", "disabled")

				Switch {
					objectName: "agentDisableSwitch_" + card.agentName
					accessibleName: qsTr("Disable agent")
					checked: section.editor.revision >= 0 && card.boolFieldWithAlias("disable", "disabled", false)
					onToggled: val => card.cardMutate(() => {
						section.editor.removeAt(["agent", card.agentName, "disabled"], false)
						section.editor.setValueAt(["agent", card.agentName, "disable"], val)
					})
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "temperature"]]
				label: qsTr("Temperature")
				badge: "temperature"
				controlWidth: 180
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "temperature"])
				onResetClicked: {
					card.resetKey("temperature")
					tempField.resetState()
				}

				NumberField {
					id: tempField
					width: parent.width
					decimals: true
					minimum: 0
					maximum: 2
					step: 0.1
					placeholderText: qsTr("Model default")
					onValueModified: val => card.cardMutate(() => {
						if (val === undefined)
							section.editor.removeAt(["agent", card.agentName, "temperature"], card.isBuiltin)
						else
							section.editor.setValueAt(["agent", card.agentName, "temperature"], val)
					})
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "top_p"]]
				label: qsTr("Top-p")
				badge: "top_p"
				controlWidth: 180
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "top_p"])
				onResetClicked: {
					card.resetKey("top_p")
					topPField.resetState()
				}

				NumberField {
					id: topPField
					width: parent.width
					decimals: true
					minimum: 0
					maximum: 1
					step: 0.05
					placeholderText: qsTr("Model default")
					onValueModified: val => card.cardMutate(() => {
						if (val === undefined)
							section.editor.removeAt(["agent", card.agentName, "top_p"], card.isBuiltin)
						else
							section.editor.setValueAt(["agent", card.agentName, "top_p"], val)
					})
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "prompt"]]
				label: qsTr("System prompt")
				badge: "prompt"
				description: qsTr("Placed at the start of the system prompt. Use {file:./prompts/name.md} for external files.")
				stacked: true
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "prompt"])
				onResetClicked: card.resetKey("prompt")

				MultilineField {
					id: promptField
					width: parent.width
					minHeight: 100
					placeholderText: qsTr("Agent instructions or {file:./prompts/agent.md}")
					onEdited: card.cardMutate(() => card.setAgentStringField("prompt", text))
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "options"]]
				label: qsTr("Request options")
				badge: "options"
				description: qsTr("Extra JSON request body fields merged over model options.")
				stacked: true
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "options"])
				onResetClicked: {
					card.resetKey("options")
					optionsEditor.resetState()
				}

				KeyValueEditor {
					id: optionsEditor
					objectName: "agentOptionsEditor_" + card.agentName
					width: parent.width
					valueMode: "json"
					subscriptionEditor: section.editor
					keyPlaceholder: qsTr("Key (e.g. reasoningEffort)")
					valuePlaceholder: qsTr("JSON value (e.g. \"high\")")
					emptyText: qsTr("No extra request options")
					onEntriesModified: nextEntries => card.cardMutate(() => {
						section.editor.setOrderedObjectAt(["agent", card.agentName, "options"], nextEntries, !section.editor.selectedFileSubscribed, card.isBuiltin)
					})
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "permission"]]
				label: qsTr("Permission overrides")
				badge: "permission"
				description: qsTr("Evaluated after global permissions (takes priority over global rules).")
				stacked: true
				showDivider: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "permission"])
				onResetClicked: {
					card.resetKey("permission")
					agentPermEditor.resetState()
				}

				PermissionRulesEditor {
					id: agentPermEditor
					objectName: "agentPermissionEditor_" + card.agentName
					width: parent.width
					allowInherit: true
					onOrderedPermissionModified: ordPerm => card.cardMutate(() => {
						section.editor.setPermissionAt(["agent", card.agentName, "permission"], ordPerm, card.isBuiltin)
					})
				}
			}

			FormRow {
				subscriptionEditor: section.editor
				subscriptionPaths: [["agent", card.agentName, "delay"]]
				label: qsTr("Tool delay overrides")
				badge: "delay"
				description: qsTr("Checked before global delays.")
				stacked: true
				showReset: section.editor.revision >= 0 && section.editor.contains(["agent", card.agentName, "delay"])
				onResetClicked: {
					card.resetKey("delay")
					card.delayMode = "inherit"
					agentDelayNumber.value = undefined
					agentDelayNumber.resetState()
					agentDelayMap.loadFromEntries([])
					agentDelayMap.resetState()
				}

				Column {
					width: parent.width
					spacing: 8

					Segmented {
						width: parent.width
						model: [
							{ text: qsTr("Inherit"), value: "inherit" },
							{ text: qsTr("All tools"), value: "number" },
							{ text: qsTr("Per-tool"), value: "map" }
						]
						value: card.delayMode
						onActivated: m => {
							if (card.delayMode === m)
								return
							section.forceActiveFocus()
							card.delayMode = m
							card.cardMutate(() => {
								if (m === "inherit") {
									section.editor.removeAt(["agent", card.agentName, "delay"], card.isBuiltin)
									agentDelayNumber.value = undefined
									agentDelayNumber.resetState()
									agentDelayMap.loadFromEntries([])
									agentDelayMap.resetState()
								} else if (m === "number") {
									agentDelayMap.loadFromEntries([])
									agentDelayMap.resetState()
									agentDelayNumber.value = 1
									agentDelayNumber.resetState()
									section.editor.setValueAt(["agent", card.agentName, "delay"], 1)
								} else {
									const init = [{ key: "bash", value: 1 }]
									agentDelayNumber.value = undefined
									agentDelayNumber.resetState()
									agentDelayMap.loadFromEntries(init)
									agentDelayMap.resetState()
									section.editor.setOrderedObjectAt(["agent", card.agentName, "delay"], init, true, card.isBuiltin)
								}
							})
						}
					}

					NumberField {
						id: agentDelayNumber
						visible: card.delayMode === "number"
						width: 200
						decimals: true
						minimum: 0
						step: 1
						suffix: "s"
						placeholderText: "1"
						onValueModified: val => card.cardMutate(() => {
							if (val === undefined)
								section.editor.removeAt(["agent", card.agentName, "delay"], card.isBuiltin)
							else
								section.editor.setValueAt(["agent", card.agentName, "delay"], val)
						})
					}

					KeyValueEditor {
						id: agentDelayMap
						objectName: "agentDelayMap_" + card.agentName
						visible: card.delayMode === "map"
						width: parent.width
						valueMode: "number"
						allowReorder: true
						minimum: 0
						keyPlaceholder: qsTr("Tool glob (e.g. bash)")
						valuePlaceholder: qsTr("Seconds")
						onEntriesModified: nextEntries => card.cardMutate(() => {
							section.editor.setOrderedObjectAt(["agent", card.agentName, "delay"], nextEntries, true, card.isBuiltin)
						})
					}
				}
			}
		}
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		text: qsTr("Built-in Agents")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	Text {
		textFormat: Text.PlainText
		width: parent.width
		text: qsTr("Override individual settings (model, variant, permissions, prompt) on built-in agents without replacing their defaults.")
		color: Theme.textMuted
		font.pixelSize: Theme.smallFontSize
		wrapMode: Text.Wrap
	}

	Repeater {
		id: builtinRepeater
		model: section.builtinAgents
		onItemAdded: section.cardsRevision++
		onItemRemoved: section.cardsRevision++

		delegate: AgentCard {
			required property var modelData
			agentName: modelData.name
			isBuiltin: true
			builtinSummary: modelData.summary
		}
	}

	Rectangle { width: parent.width; height: 1; color: Theme.border }

	Text {
		textFormat: Text.PlainText
		width: parent.width
		topPadding: 4
		text: qsTr("Custom Agents")
		color: Theme.text
		font { pixelSize: Theme.fontSize; bold: true }
	}

	Item {
		width: parent.width
		implicitHeight: newAgentField.implicitHeight

		DialogField {
			id: newAgentField
			objectName: "newCustomAgentField"
			anchors { left: parent.left; right: addAgentBtn.left; rightMargin: 8; top: parent.top }
			placeholderText: qsTr("Custom agent name (e.g. reviewer, security)")
			onEdited: errorText = ""
			onAccepted: section.addCustomAgent()
		}

		DialogButton {
			id: addAgentBtn
			objectName: "addCustomAgentButton"
			anchors { right: parent.right; top: parent.top }
			kind: DialogButton.Primary
			text: qsTr("+ Add Custom Agent")
			onClicked: section.addCustomAgent()
		}
	}

	Text {
		textFormat: Text.PlainText
		visible: section.customAgentKeys.length === 0
		width: parent.width
		text: qsTr("No custom agents defined in this file.")
		color: Theme.textMuted
		font.pixelSize: Theme.smallFontSize
	}

	Repeater {
		id: customRepeater
		model: section.customAgentKeys
		onItemAdded: section.cardsRevision++
		onItemRemoved: section.cardsRevision++

		delegate: AgentCard {
			required property string modelData
			agentName: modelData
			isBuiltin: false
		}
	}
}
