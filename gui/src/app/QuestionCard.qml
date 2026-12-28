pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import RefGui

// The model's question to the user, above the input box: one list to pick from, or a tab per
// question with a last tab to check the answers. The keys come from the session pane (see
// ChatSession.answerKey); the mouse works on its own.
Rectangle {
	id: card

	required property QuestionPrompt prompt
	// The most the card may take; the choices scroll beyond it.
	property real maxHeight: 400
	property bool readOnly: false
	property bool dockScrollable: false
	readonly property Flickable viewport: choices
	signal revealRequested(Item viewport)
	signal interacted()

	readonly property int padding: 14
	readonly property int spacing: 8
	readonly property int tabHeight: 26
	readonly property int tabPadding: 10
	readonly property int tabSpacing: 6
	readonly property int tabMinWidth: 56
	readonly property real borderOpacity: 0.6
	readonly property real busyOpacity: 0.5
	readonly property string hint: {
		if (card.readOnly)
			return qsTr("Read-only")
		if (prompt.busy)
			return qsTr("Sending…")
		if (prompt.editing)
			return prompt.simple ? qsTr("Enter submit · Esc back") : qsTr("Enter done · Esc back")
		if (prompt.simple)
			return qsTr("↑↓ select · Enter submit · Esc dismiss")
		if (prompt.confirming)
			return qsTr("←→ tab · Enter submit · Esc dismiss")
		return prompt.multiple ? qsTr("←→ tab · ↑↓ select · Enter toggle · Esc dismiss") : qsTr("←→ tab · ↑↓ select · Enter select · Esc dismiss")
	}
	readonly property real fixedHeight: 2 * padding + footer.height + spacing
	readonly property real naturalHeight: fixedHeight + body.implicitHeight
	readonly property real minimumHeight: prompt.active ? Math.min(naturalHeight, fixedHeight + Theme.fieldHeight) : 0
	readonly property bool editing: prompt.editing

	function focusEditingAnswer(): void {
		if (!editing || !prompt.active)
			return
		const customRow = options.itemAt(options.count - 1) as QuestionRow
		if (customRow)
			customRow.focusEditingAnswer()
	}

	readonly property string promptKey: prompt.callId + ":" + prompt.page
	visible: prompt.active
	height: prompt.active ? Math.min(naturalHeight, maxHeight) : 0
	radius: Theme.radius
	color: Theme.surface
	border.color: Qt.alpha(Theme.accent, borderOpacity)

	onPromptKeyChanged: {
		hoverGuard.reset()
		scroller.stop()
		choices.cancelFlick()
		choices.contentY = 0
		Qt.callLater(resetPage, promptKey)
	}
	function resetPage(key: string): void {
		if (key === promptKey && prompt.active)
			revealRequested(card)
	}

	// Only explicit navigation and editing follow the highlight, never hover or a default answer.
	function revealCurrent(): void {
		Qt.callLater(revealRow, promptKey, editing)
	}
	function revealRow(key: string, wasEditing: bool): void {
		if (key !== promptKey || wasEditing !== editing || !prompt.active || prompt.confirming)
			return
		// The custom field is the last option. Hover can move the highlight while it has focus.
		const row = options.itemAt(editing ? options.count - 1 : prompt.highlightedRow)
		if (!row)
			return
		list.forceLayout()
		body.forceLayout()
		const top = row.mapToItem(choices.contentItem, 0, 0).y
		const bottom = top + row.height
		let y = choices.contentY
		if (row.height > choices.height)
			y = editing ? top + (row.height - choices.height) / 2 : top
		else if (top < y)
			y = top
		else if (bottom > y + choices.height)
			y = bottom - choices.height
		scroller.stop()
		choices.cancelFlick()
		choices.contentY = Math.max(scroller.minContentY, Math.min(y, scroller.maxContentY))
		revealRequested(choices)
	}
	onEditingChanged: if (editing) revealCurrent()

	PointerMoveGuard { id: hoverGuard }

	Flickable {
		id: choices
		objectName: "questionViewport"
		x: card.padding / 2
		y: card.padding
		width: parent.width - card.padding
		height: Math.max(0, card.height - card.fixedHeight)
		contentWidth: width
		contentHeight: body.implicitHeight
		interactive: scroller.maxContentY > scroller.minContentY + scroller.boundEpsilon
		acceptedButtons: Qt.NoButton
		boundsBehavior: Flickable.StopAtBounds
		clip: true
		onHeightChanged: if (card.editing) card.revealCurrent()
		onContentHeightChanged: if (card.editing) card.revealCurrent()
		ScrollBar.vertical: ThemedScrollBar { scrollActive: scroller.active }
		SmoothScroller {
			id: scroller
			parent: choices
			target: choices
			propagateAtBounds: card.dockScrollable || !choices.interactive
		}

		Column {
			id: body
			width: choices.width
			spacing: card.spacing

			Column {
				id: heading
				x: card.padding / 2
				width: parent.width - card.padding
				spacing: card.spacing

				// The tabs share the card's width: a long heading is cut short, not pushed out of a narrow tile.
				RowLayout {
					visible: !card.prompt.simple
					width: parent.width
					height: card.tabHeight
					spacing: card.tabSpacing

					Repeater {
						model: card.prompt.tabs

						Rectangle {
							id: tab

							required property int index
							required property var modelData

							Layout.preferredWidth: tabLabel.implicitWidth + 2 * card.tabPadding
							Layout.maximumWidth: Layout.preferredWidth // never wider than its text, only narrower when the row is full
							Layout.fillWidth: true
							// A heading shrinks to a stub; the last tab keeps its word.
							Layout.minimumWidth: modelData.confirm ? Layout.preferredWidth : Math.min(Layout.preferredWidth, card.tabMinWidth)
							Layout.preferredHeight: card.tabHeight
							radius: height / 2
							color: modelData.current ? Theme.accent : "transparent"
							border.color: modelData.current ? "transparent" : Theme.border

							Text {
								id: tabLabel
								textFormat: Text.PlainText
								anchors { fill: parent; leftMargin: card.tabPadding; rightMargin: card.tabPadding }
								horizontalAlignment: Text.AlignHCenter
								verticalAlignment: Text.AlignVCenter
								elide: Text.ElideRight
								text: (tab.modelData.answered ? "✓ " : "") + tab.modelData.title
								color: tab.modelData.current ? Theme.onAccent : tab.modelData.answered ? Theme.text : Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}

							TapHandler { enabled: !card.prompt.busy; onTapped: card.prompt.goToPage(tab.index) }
							HoverHandler { cursorShape: Qt.PointingHandCursor }
							Accessible.role: Accessible.PageTab
							Accessible.name: modelData.title
						}
					}
				}

				Text {
					textFormat: Text.PlainText
					width: parent.width
					text: "? " + card.prompt.header
					color: Theme.infoText
					font.pixelSize: Theme.fontSize
					font.bold: true
					elide: Text.ElideRight
				}

				Text {
					textFormat: Text.PlainText
					width: parent.width
					text: card.prompt.text
					color: Theme.text
					font.pixelSize: Theme.secondaryFontSize
					wrapMode: Text.Wrap
				}
			}

			Column {
				id: list
				opacity: card.prompt.busy ? card.busyOpacity : 1
				width: parent.width

				Repeater {
					id: options
					model: card.prompt.rows

					QuestionRow {

						required property var modelData

						width: list.width
						label: modelData.label
						description: modelData.description
						isDefault: modelData.isDefault
						checked: modelData.checked
						highlighted: index === card.prompt.highlightedRow
						number: modelData.number
						custom: modelData.custom
						multiple: card.prompt.multiple
						editing: card.prompt.editing
						customText: card.prompt.customText
						busy: card.prompt.busy
						readOnly: card.readOnly

						onActivated: if (card.enabled) card.prompt.activateRow(index)
						onHovered: scenePos => {
							if (hoverGuard.movedTo(scenePos))
								card.prompt.setHighlight(index)
						}
						onCommitted: text => card.prompt.commitCustom(text)
						onCancelled: card.prompt.cancelCustom()
					}
				}

				Repeater {
					model: card.prompt.summary

					Row {
						id: entry

						required property var modelData

						width: list.width
						leftPadding: card.padding / 2
						spacing: card.spacing

						Text {
							id: entryHeader
							textFormat: Text.PlainText
							text: entry.modelData.header
							color: Theme.textMuted
							font.pixelSize: Theme.secondaryFontSize
						}
						Text {
							textFormat: Text.PlainText
							width: entry.width - entry.leftPadding - entryHeader.width - entry.spacing
							text: entry.modelData.answer
							color: entry.modelData.answered ? Theme.text : Theme.warningText
							font.pixelSize: Theme.secondaryFontSize
							wrapMode: Text.Wrap
						}
					}
				}
			}
		}
	}

	Item {
		id: footer
		x: card.padding
		y: card.height - card.padding - height
		width: parent.width - 2 * card.padding
		height: Theme.buttonHeight

		Text {
			textFormat: Text.PlainText
			anchors { left: parent.left; right: buttons.left; rightMargin: card.spacing; verticalCenter: parent.verticalCenter }
			text: card.hint
			color: Theme.textMuted
			font.pixelSize: Theme.smallFontSize
			elide: Text.ElideRight
		}

		Row {
			id: buttons
			anchors { right: parent.right; verticalCenter: parent.verticalCenter }
			visible: !card.readOnly
			spacing: card.spacing

			DialogButton {
				small: true
				text: qsTr("Dismiss")
				enabled: !card.prompt.busy
				onClicked: card.prompt.dismiss()
			}
			DialogButton {
				small: true
				kind: DialogButton.Primary
				visible: card.prompt.confirming
				text: qsTr("Submit")
				enabled: !card.prompt.busy
				onClicked: card.prompt.submit()
			}
		}
	}

	// Passive overlay: observes clicks on any child (rows, tabs, buttons, TextInput)
	// without accepting the point, so internal handlers and text editing work normally.
	Item {
		anchors.fill: parent

		PointHandler {
			enabled: !card.readOnly && card.prompt.active
			acceptedButtons: Qt.LeftButton
			target: null

			property bool tracking: false
			property point pressScenePos: Qt.point(0, 0)

			onCanceled: tracking = false
			onEnabledChanged: if (!enabled) tracking = false
			onActiveChanged: {
				if (active) {
					tracking = true
					pressScenePos = point.scenePressPosition
					return
				}
				if (!tracking)
					return
				tracking = false
				const releaseScenePos = point.scenePosition
				if (Math.hypot(releaseScenePos.x - pressScenePos.x, releaseScenePos.y - pressScenePos.y) > Application.styleHints.startDragDistance)
					return
				card.interacted()
			}
		}
	}

	Accessible.role: Accessible.Dialog
	Accessible.name: prompt.header
}
