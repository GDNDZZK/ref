import QtQuick
import RefGui

// A running session in the sidebar: state dot, title, directory and run time, to-do progress.
// Permission requests and failed turns stand out.
Item {
	id: row

	required property string sessionId
	required property string displayTitle
	required property string title
	required property string name
	required property string dirName
	required property string activity
	required property string lastError
	required property bool hasError
	required property bool hasPermission
	required property double busySince
	required property int todoDone
	required property int todoTotal
	required property bool todoAllDone
	required property bool isCurrent
	required property bool isTile
	required property bool pinned
	required property string rootId
	required property int rootColorIndex
	required property int index

	property int pinnedCount: 0
	property bool renaming: false
	property bool anyDragging: false
	property bool dragging: false
	property real dragCardY: 0
	property bool settlingDrag: false
	property bool allowClose: true
	property bool unpinPending: false
	property bool unpinHold: false

	signal dragActiveChanged(string sessionId, bool active)
	signal reorderRequested(string sessionId, int toIndex)
	readonly property bool working: Activity.isWorking(activity)
	readonly property bool failed: Activity.isFailed(activity, hasError)
	readonly property bool retrying: activity === Activity.retrying
	readonly property bool attention: hasPermission || failed
	readonly property int groupCount: {
		const view = ListView.view
		if (!view)
			return 0
		return pinned ? Math.min(view.count, pinnedCount) : Math.max(0, view.count - pinnedCount)
	}
	readonly property bool hovered: hover.hovered
	readonly property bool showHoverActions: hover.hovered && !row.anyDragging && !row.renaming
	readonly property bool effectivePinned: row.pinned && !row.unpinPending
	readonly property bool showPinButton: row.effectivePinned || row.unpinPending || row.unpinHold || row.showHoverActions
	readonly property bool showCloseButton: row.allowClose && row.showHoverActions
	readonly property bool canDetach: isCurrent && !Workspace.splitView
	readonly property bool canUnfocusTile: Workspace.splitView && !Workspace.floatingMode && isTile && Workspace.zoomedId === "" && Workspace.focusedTileId === sessionId
	readonly property var rootPalette: [Theme.agentBlue, Theme.agentPurple, Theme.agentGreen, Theme.agentOrange, Theme.agentCyan, Theme.agentYellow, Theme.agentRed]
	readonly property bool hasRoot: rootId !== ""
	readonly property color tileBarColor: !hasRoot
		? Theme.textMuted
		: (rootColorIndex >= 0 ? rootPalette[rootColorIndex % rootPalette.length] : Theme.hashColor(rootId))
	readonly property int renameEntry: 0 // index in the context menu
	// What the line under the title says.
	readonly property string subtitle: {
		if (activity === Activity.waitingQuestion)
			return qsTr("Waiting for your answer")
		if (hasPermission)
			return qsTr("Needs permission")
		if (failed)
			return lastError.split("\n")[0]
		if (retrying)
			return qsTr("Retrying")
		if (activity === Activity.compacting)
			return qsTr("Compacting")
		const peerName = row.name.trim()
		const parts = []
		if (dirName !== "")
			parts.push(dirName)
		if (busySince > 0)
			parts.push(Format.elapsed(ticker.now - busySince))
		if (peerName !== "" && peerName !== row.displayTitle.trim())
			parts.push(peerName)
		return parts.join(" · ")
	}
	readonly property color faceColor: {
		if (hasPermission)
			return Theme.warningSurface
		if (isCurrent)
			return Theme.userBubble
		return hover.hovered ? Theme.surfaceHover : "transparent"
	}
	readonly property color borderColor: {
		if (hasPermission)
			return Theme.warningBorder
		return isCurrent ? Theme.userBubbleBorder : "transparent"
	}

	function startRename() {
		renaming = true
		renameInput.text = row.title !== "" ? row.title : row.displayTitle
		renameInput.forceActiveFocus()
		renameInput.selectAll()
	}

	function commitRename() {
		if (!renaming)
			return
		renaming = false
		const next = renameInput.text.trim()
		const initial = (row.title !== "" ? row.title : row.displayTitle).trim()
		if (next !== "" && next !== initial)
			Workspace.renameSession(sessionId, next)
	}

	width: ListView.view ? ListView.view.width : 0
	height: Theme.sidebarRowHeight
	z: row.dragging ? 10 : 0
	onYChanged: {
		if (dragging)
			dragCardY = dragArea.dragVisualTop - y
	}
	onPinnedChanged: {
		if (pinned) {
			unpinPending = false
			unpinCommitTimer.stop()
			unpinSafetyTimer.stop()
			unpinHold = false
			unpinHoldTimer.stop()
		} else if (unpinPending) {
			unpinCommitTimer.stop()
			unpinSafetyTimer.stop()
			unpinPending = false
		} else {
			unpinHold = true
			unpinHoldTimer.restart()
		}
	}
	onSessionIdChanged: {
		unpinPending = false
		unpinCommitTimer.stop()
		unpinSafetyTimer.stop()
		unpinHold = false
		unpinHoldTimer.stop()
	}

	Timer {
		id: unpinCommitTimer
		interval: 430
		onTriggered: {
			if (row.unpinPending) {
				row.unpinHold = false
				unpinSafetyTimer.restart()
				Workspace.setSessionPinned(row.sessionId, false)
			}
		}
	}
	Timer {
		id: unpinSafetyTimer
		interval: 3000
		repeat: false
		onTriggered: {
			row.unpinPending = false
		}
	}
	Timer {
		id: unpinHoldTimer
		interval: 430
		onTriggered: row.unpinHold = false
	}

	Ticker {
		id: ticker
		interval: Format.msPerSecond
		running: row.busySince > 0 && row.visible
	}

	Rectangle {
		id: card
		x: Theme.sidebarPadding
		y: row.dragging ? row.dragCardY : 0
		width: parent.width - 2 * Theme.sidebarPadding
		height: parent.height
		radius: Theme.radius
		color: row.faceColor
		border.color: row.dragging ? Theme.accentText : row.borderColor
		scale: (dragArea.pressed && !row.dragging) ? Motion.pressedScaleRow : 1

		Behavior on y {
			enabled: row.settlingDrag
			NumberAnimation {
				duration: Motion.quick
				easing.type: Motion.ease
				onFinished: row.settlingDrag = false
			}
		}
		Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		Behavior on border.color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		Behavior on scale { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		// Marks the sessions shown as tiles in split view.
		Rectangle {
			objectName: "sessionRowTileBar"
			width: 2
			height: parent.height - 2 * 10
			anchors.verticalCenter: parent.verticalCenter
			radius: 1
			color: row.tileBarColor
			opacity: row.isTile ? 1 : 0

			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
			Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		}

		SessionDot {
			x: 12
			y: 14
			activity: row.activity
			hasError: row.hasError
		}

		Text {
			textFormat: Text.PlainText
			id: titleText
			x: 30
			y: 8
			width: Math.max(0, (tail.width > 0 ? tail.x - 8 : parent.width - 12) - x)
			height: 20
			verticalAlignment: Text.AlignVCenter
			text: row.displayTitle
			color: Theme.text
			font.pixelSize: Theme.compactFontSize
			elide: Text.ElideRight
			visible: !row.renaming
		}

		TextInput {
			id: renameInput
			x: 30
			y: 8
			width: Math.max(0, (tail.width > 0 ? tail.x - 8 : parent.width - 12) - x)
			height: 20
			visible: row.renaming
			color: Theme.text
			selectionColor: Theme.selection
			selectedTextColor: Theme.text
			font.pixelSize: Theme.compactFontSize
			clip: true
			onAccepted: row.commitRename()
			onActiveFocusChanged: if (!activeFocus) row.commitRename()
			Keys.onEscapePressed: row.renaming = false
		}

		Text {
			id: subtitleText
			objectName: "sessionRowSubtitle"
			textFormat: Text.PlainText
			x: 30
			y: 30
			width: Math.max(0, (row.showCloseButton ? closeButton.x - 6 : parent.width - 12) - x)
			height: 20
			verticalAlignment: Text.AlignVCenter
			text: row.subtitle
			color: row.hasPermission || row.retrying ? Theme.warningText : row.failed ? Theme.dangerText : Theme.textMuted
			font.pixelSize: Theme.smallFontSize
			elide: Text.ElideRight
		}

		// Row 1 right side: status/to-do badges stay visible and pin stays anchored at the far right.
		Item {
			id: tail
			z: pinButton.hovered ? 2 : 1
			anchors { right: parent.right; rightMargin: 12; top: parent.top; topMargin: 7 }
			height: 20
			width: row.showPinButton ? (statusRow.width > 0 ? 20 + 4 + statusRow.width : 20) : statusRow.width

			Row {
				id: statusRow
				objectName: "sessionRowStatus"
				anchors { right: row.showPinButton ? pinButton.left : parent.right; rightMargin: row.showPinButton ? 4 : 0; verticalCenter: parent.verticalCenter }
				spacing: 4

				Icon {
					anchors.verticalCenter: parent.verticalCenter
					name: row.activity === Activity.waitingQuestion ? "question" : "lock"
					size: 16
					color: Theme.warningText
					visible: row.hasPermission
				}
				AlertBadge {
					anchors.verticalCenter: parent.verticalCenter
					implicitWidth: 14
					implicitHeight: 14
					visible: row.failed && !row.hasPermission
				}
				Icon {
					anchors.verticalCenter: parent.verticalCenter
					name: "check"
					size: 16
					color: Theme.successText
					visible: row.todoAllDone && !row.attention
				}
				Text {
					textFormat: Text.PlainText
					anchors.verticalCenter: parent.verticalCenter
					text: row.todoDone + "/" + row.todoTotal
					color: row.todoAllDone ? Theme.successText : Theme.textMuted
					font.pixelSize: Theme.smallFontSize
					visible: row.todoTotal > 0 && !row.attention
				}
			}

			IconButton {
				id: pinButton
				objectName: "sessionRowPinButton"
				anchors { right: parent.right; verticalCenter: parent.verticalCenter }
				buttonSize: 20
				iconName: "pin"
				iconSize: 14
				iconColor: row.effectivePinned ? Theme.accentText : Theme.textMuted
				opacity: row.showPinButton ? 1 : 0
				visible: opacity > 0
				enabled: !row.anyDragging && !row.renaming
				tooltipText: row.effectivePinned ? qsTr("Unpin") : qsTr("Pin")
				Accessible.name: row.effectivePinned ? qsTr("Unpin") : qsTr("Pin")
				onClicked: {
					if (row.unpinPending)
						return
					if (row.pinned) {
						row.unpinPending = true
						unpinCommitTimer.restart()
					} else {
						Workspace.setSessionPinned(row.sessionId, true)
					}
				}

				Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
			}
		}

		// Row 2 right side: close button appears on hover without shifting row 1 pin/status.
		IconButton {
			id: closeButton
			objectName: "sessionRowCloseButton"
			z: closeButton.hovered ? 2 : 1
			anchors { right: parent.right; rightMargin: 12; verticalCenter: subtitleText.verticalCenter }
			buttonSize: 20
			iconName: "close"
			iconSize: 14
			opacity: row.showCloseButton ? 1 : 0
			visible: row.allowClose && opacity > 0
			enabled: row.allowClose && !row.anyDragging && !row.renaming
			Accessible.name: qsTr("Close session")
			onClicked: Workspace.requestCloseSession(row.sessionId)

			Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		}
	}

	HoverHandler {
		id: hover
		enabled: !row.renaming && (!row.anyDragging || row.dragging)
		cursorShape: row.dragging ? Qt.ClosedHandCursor : Qt.PointingHandCursor
	}
	MouseArea {
		id: dragArea
		anchors.fill: parent
		acceptedButtons: Qt.LeftButton
		enabled: !row.renaming
		preventStealing: row.dragging
		cursorShape: row.dragging ? Qt.ClosedHandCursor : Qt.PointingHandCursor

		property real pressX: 0
		property real pressY: 0
		property real pressOffsetY: 0
		property real dragVisualTop: 0
		property real lastSceneX: 0
		property real lastSceneY: 0
		property bool movedBeforeHold: false
		property bool wasDragging: false
		property int scrollDirection: 0
		readonly property int holdDelayMs: 280
		readonly property real moveThreshold: 6
		readonly property real autoScrollMargin: 24
		readonly property real autoScrollStep: 4

		function minGroupIndex(view) {
			return row.pinned ? 0 : Math.max(0, Math.min(view.count - 1, row.pinnedCount))
		}

		function maxGroupIndex(view) {
			return row.pinned ? Math.max(0, Math.min(view.count - 1, row.pinnedCount - 1)) : Math.max(0, view.count - 1)
		}

		function hitsAction(button, mouse) {
			if (!button.visible)
				return false
			const p = row.mapToItem(button, mouse.x, mouse.y)
			return p.x >= 0 && p.y >= 0 && p.x <= button.width && p.y <= button.height
		}

		function updateDrag() {
			const view = row.ListView.view
			if (!row.dragging || !view)
				return
			if (view.count <= 1 || row.groupCount <= 1) {
				finishDrag(false)
				return
			}
			const contentPt = view.contentItem.mapFromItem(null, lastSceneX, lastSceneY)
			const stride = Theme.sidebarRowHeight + view.spacing
			const minIdx = minGroupIndex(view)
			const maxIdx = maxGroupIndex(view)
			const maxTop = Math.max(0, view.contentHeight - row.height)
			const minRelY = Math.min(maxTop, minIdx * stride)
			const maxRelY = Math.min(maxTop, maxIdx * stride)
			const relY = Math.max(minRelY, Math.min(maxRelY, contentPt.y - view.originY - pressOffsetY))
			dragVisualTop = view.originY + relY
			row.dragCardY = dragVisualTop - row.y
			const targetIndex = stride > 0
				? Math.max(minIdx, Math.min(maxIdx, Math.round(relY / stride)))
				: row.index
			if (targetIndex !== row.index)
				row.reorderRequested(row.sessionId, targetIndex)
			if (view.contentHeight > view.height) {
				const minY = view.originY
				const maxY = view.originY + Math.max(0, view.contentHeight - view.height)
				const viewPt = view.mapFromItem(null, lastSceneX, lastSceneY)
				if (viewPt.y < autoScrollMargin && view.contentY > minY)
					scrollDirection = -1
				else if (viewPt.y > view.height - autoScrollMargin && view.contentY < maxY)
					scrollDirection = 1
				else
					scrollDirection = 0
			} else {
				scrollDirection = 0
			}
		}

		function finishDrag(animateSettle) {
			holdTimer.stop()
			scrollDirection = 0
			if (!row.dragging)
				return
			if (animateSettle && Math.abs(card.y) >= 0.5)
				row.settlingDrag = true
			else
				row.settlingDrag = false
			row.dragging = false
			row.dragCardY = 0
			row.dragActiveChanged(row.sessionId, false)
		}

		Timer {
			id: holdTimer
			interval: dragArea.holdDelayMs
			repeat: false
			onTriggered: {
				if (!dragArea.pressed || dragArea.movedBeforeHold || row.renaming)
					return
				const view = row.ListView.view
				if (!view || view.count <= 1 || row.groupCount <= 1)
					return
				row.settlingDrag = false
				row.dragging = true
				dragArea.wasDragging = true
				row.dragActiveChanged(row.sessionId, true)
				dragArea.updateDrag()
			}
		}

		Timer {
			id: autoScrollTimer
			interval: 16
			repeat: true
			running: row.dragging && dragArea.scrollDirection !== 0
			onTriggered: {
				const view = row.ListView.view
				if (!view || !row.dragging) {
					dragArea.scrollDirection = 0
					return
				}
				const minY = view.originY
				const maxY = view.originY + Math.max(0, view.contentHeight - view.height)
				const nextY = Math.max(minY, Math.min(maxY, view.contentY + dragArea.scrollDirection * dragArea.autoScrollStep))
				if (nextY === view.contentY) {
					dragArea.scrollDirection = 0
					return
				}
				view.contentY = nextY
				dragArea.updateDrag()
			}
		}

		onPressed: mouse => {
			if (hitsAction(closeButton, mouse) || hitsAction(pinButton, mouse)) {
				mouse.accepted = false
				return
			}
			pressX = mouse.x
			pressY = mouse.y
			pressOffsetY = mouse.y
			const scenePt = dragArea.mapToItem(null, mouse.x, mouse.y)
			lastSceneX = scenePt.x
			lastSceneY = scenePt.y
			movedBeforeHold = false
			wasDragging = false
			scrollDirection = 0
			if (row.ListView.view && row.ListView.view.count > 1 && row.groupCount > 1)
				holdTimer.start()
		}
		onPositionChanged: mouse => {
			const scenePt = dragArea.mapToItem(null, mouse.x, mouse.y)
			lastSceneX = scenePt.x
			lastSceneY = scenePt.y
			if (!row.dragging) {
				if (Math.hypot(mouse.x - pressX, mouse.y - pressY) > moveThreshold) {
					holdTimer.stop()
					movedBeforeHold = true
				}
				return
			}
			updateDrag()
		}
		onReleased: finishDrag(true)
		onCanceled: finishDrag(true)
		onEnabledChanged: if (!enabled) finishDrag(false)
		onClicked: {
			if (row.renaming || wasDragging || movedBeforeHold)
				return
			if (row.canDetach)
				Workspace.detachCurrent()
			else if (row.canUnfocusTile)
				Workspace.focusTile("")
			else
				Workspace.openSession(row.sessionId)
		}
		onDoubleClicked: {
			if (row.dragging)
				return
			holdTimer.stop()
			row.startRename()
		}
		Component.onDestruction: finishDrag(false)
	}
	Connections {
		target: row.ListView.view
		function onCountChanged() {
			const view = row.ListView.view
			if (row.dragging && (!view || view.count <= 1 || row.groupCount <= 1))
				dragArea.finishDrag(false)
		}
	}
	TapHandler {
		acceptedButtons: Qt.RightButton
		enabled: !row.dragging && !row.renaming
		onTapped: point => menu.openAt(point.position)
	}

	ContextMenu {
		id: menu
		entries: {
			const items = [
				{text: qsTr("Rename"), action: "rename"},
				{text: row.pinned ? qsTr("Unpin") : qsTr("Pin"), action: "pin"}
			]
			if (row.canDetach)
				items.push({text: qsTr("Move to background"), action: "detach"})
			if (row.allowClose) {
				items.push({text: qsTr("Filter spawned history"), action: "filterSpawned"})
				items.push({text: qsTr("Close"), danger: true, action: "close"})
			}
			return items
		}
		onTriggered: index => {
			const action = menu.entries[index].action
			if (action === "rename")
				row.startRename()
			else if (action === "pin")
				Workspace.setSessionPinned(row.sessionId, !row.pinned)
			else if (action === "detach")
				Workspace.detachCurrent()
			else if (action === "filterSpawned")
				Workspace.filterHistoryByCreator(row.sessionId)
			else if (action === "close")
				Workspace.requestCloseSession(row.sessionId)
		}
	}
}
