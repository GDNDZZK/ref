import QtQuick
import RefGui

// A past session in the sidebar: title, directory and when it was last used.
Item {
	id: row

	required property string sessionId
	required property string displayTitle
	required property string dirName
	required property double updatedAt
	required property string parentId
	required property string creatorName
	required property bool pinned
	required property string name
	required property bool isLoaded
	property bool unpinPending: false
	property bool unpinHold: false
	readonly property bool effectivePinned: row.pinned && !row.unpinPending

	readonly property string creatorLabel: row.parentId !== "" ? (row.creatorName !== "" ? row.creatorName : row.parentId) : ""
	readonly property string detailText: {
		if (!row.isLoaded)
			return ""
		const parts = []
		if (row.dirName !== "")
			parts.push(row.dirName)
		parts.push(Format.relativeTime(row.updatedAt))
		if (creatorLabel !== "")
			parts.push("\u27f2 " + creatorLabel)
		const peerName = row.name.trim()
		if (peerName !== "" && peerName !== row.displayTitle.trim())
			parts.push(peerName)
		return parts.join(" · ")
	}

	width: ListView.view ? ListView.view.width : 0
	height: Theme.sidebarHistoryRowHeight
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

	Rectangle {
		anchors { fill: parent; leftMargin: Theme.sidebarPadding; rightMargin: Theme.sidebarPadding }
		radius: Theme.radius
		color: row.isLoaded && hover.hovered ? Theme.surfaceHover : "transparent"
		scale: row.isLoaded && openTap.pressed ? Motion.pressedScaleRow : 1

		Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		Behavior on scale { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }

		Item {
			objectName: "historyRowPlaceholder"
			anchors.fill: parent
			visible: !row.isLoaded

			Rectangle {
				x: 12
				y: 9
				width: Math.max(0, Math.round((parent.width - 24) * 0.68))
				height: 11
				radius: Theme.radiusSmall
				color: Theme.surfaceHover
				opacity: 0.7
			}
			Rectangle {
				x: 12
				y: 26
				width: Math.max(0, Math.round((parent.width - 24) * 0.44))
				height: 9
				radius: Theme.radiusSmall
				color: Theme.surfaceHover
				opacity: 0.7
			}
		}

		Text {
			id: title
			textFormat: Text.PlainText
			visible: row.isLoaded
			x: 12
			y: 5
			width: (pinButton.visible ? pinButton.x - 4 : parent.width - 12) - x
			height: 18
			verticalAlignment: Text.AlignVCenter
			text: row.displayTitle
			color: Theme.text
			font.pixelSize: Theme.compactFontSize
			elide: Text.ElideRight
		}
		Text {
			textFormat: Text.PlainText
			visible: row.isLoaded
			x: 12
			y: 23
			width: parent.width - 2 * 12
			text: row.detailText
			color: Theme.textMuted
			font.pixelSize: Theme.smallFontSize
			elide: Text.ElideRight
		}
		Item {
			visible: row.isLoaded
			anchors { left: parent.left; top: parent.top; bottom: parent.bottom; right: pinButton.visible ? pinButton.left : parent.right }

			TapHandler {
				id: openTap
				enabled: row.isLoaded
				onTapped: Workspace.openSession(row.sessionId)
			}
		}
		IconButton {
			id: pinButton
			anchors { right: parent.right; rightMargin: 10; verticalCenter: title.verticalCenter }
			buttonSize: 22
			iconName: "pin"
			iconSize: 16
			iconColor: row.effectivePinned ? Theme.accentText : Theme.textMuted
			opacity: row.effectivePinned || row.unpinPending || row.unpinHold || hover.hovered ? 1 : 0
			visible: row.isLoaded && opacity > 0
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

	HoverHandler {
		id: hover
		enabled: row.isLoaded
		cursorShape: Qt.PointingHandCursor
	}
	TapHandler {
		enabled: row.isLoaded
		acceptedButtons: Qt.RightButton
		onTapped: point => menu.openAt(point.position)
	}

	ContextMenu {
		id: menu
		entries: {
			const items = [
				{text: row.pinned ? qsTr("Unpin") : qsTr("Pin"), action: "pin"}
			]
			if (row.parentId !== "")
				items.push({text: qsTr("Filter history by creator"), action: "filterCreator"})
			items.push({text: qsTr("Filter spawned history"), action: "filterSpawned"})
			items.push({text: qsTr("Delete"), danger: true, action: "delete"})
			return items
		}
		onTriggered: index => {
			const action = menu.entries[index].action
			if (action === "pin")
				Workspace.setSessionPinned(row.sessionId, !row.pinned)
			else if (action === "filterCreator")
				Workspace.filterHistoryByCreator(row.parentId)
			else if (action === "filterSpawned")
				Workspace.filterHistoryByCreator(row.sessionId)
			else
				Workspace.openDialog(DialogId.deleteHistory, {sessionId: row.sessionId, title: row.displayTitle})
		}
	}
}
