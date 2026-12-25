import QtQuick
import RefGui

// The backend stopped while sessions were open and offers to bring them back (Workspace.restoreOffer,
// each {name, interrupted}). Shown under the Running header, folded lists or not; not in observer
// mode, where answering is a write. Restore answers for all of them; Ignore leaves them in history.
Rectangle {
	id: card

	// Rows listed before the rest is summed up as "N more".
	readonly property int maxListedSessions: 5
	readonly property var sessions: Workspace.restoreOffer
	readonly property int listedCount: Math.min(sessions.length, maxListedSessions)
	readonly property real textInset: Theme.listLabelInset - Theme.sidebarPadding
	readonly property int rowHeight: 22
	readonly property int rowGap: 4
	readonly property int buttonGap: 8
	readonly property int tagPaddingX: 7
	readonly property int tagGap: 8

	objectName: "restoreCard"
	x: Theme.sidebarPadding
	width: parent.width - 2 * Theme.sidebarPadding
	// No room while hidden, so the list below keeps its place.
	height: visible ? content.height + 2 * Theme.sidebarPadding + 2 * border.width : 0
	visible: sessions.length > 0 && !Workspace.readOnly
	radius: Theme.radius
	color: Theme.warningSurface
	border.width: 1
	border.color: Theme.warningBorder

	Column {
		id: content
		x: card.textInset
		y: Theme.sidebarPadding
		width: parent.width - 2 * card.textInset
		spacing: card.rowGap

		Text {
			textFormat: Text.PlainText
			width: parent.width
			text: qsTr("Restore %n session(s) from last time?", "", card.sessions.length)
			color: Theme.text
			font.pixelSize: Theme.captionFontSize
			elide: Text.ElideRight
		}

		// One session: its name, and whether the stop cut it short.
		Repeater {
			model: card.listedCount

			Item {
				id: row
				required property int index

				width: content.width
				height: card.rowHeight

				Text {
					textFormat: Text.PlainText
					anchors { left: parent.left; right: tag.left; rightMargin: card.tagGap; verticalCenter: parent.verticalCenter }
					text: card.sessions[row.index].name
					color: Theme.text
					font.pixelSize: Theme.smallFontSize
					elide: Text.ElideRight
				}

				Rectangle {
					id: tag
					readonly property bool interrupted: card.sessions[row.index].interrupted
					anchors { right: parent.right; verticalCenter: parent.verticalCenter }
					width: tagLabel.implicitWidth + 2 * card.tagPaddingX
					height: tagLabel.implicitHeight + 4
					radius: height / 2
					color: interrupted ? Theme.warningBorder : Theme.surface
					border.width: 1
					border.color: interrupted ? "transparent" : Theme.border

					Text {
						textFormat: Text.PlainText
						id: tagLabel
						anchors.centerIn: parent
						text: tag.interrupted ? qsTr("Interrupted") : qsTr("Idle")
						color: tag.interrupted ? Theme.text : Theme.textMuted
						font.pixelSize: Theme.microFontSize
					}
				}
			}
		}

		Text {
			textFormat: Text.PlainText
			width: parent.width
			visible: card.sessions.length > card.listedCount
			text: qsTr("%1 more").arg(card.sessions.length - card.listedCount)
			color: Theme.textMuted
			font.pixelSize: Theme.smallFontSize
			elide: Text.ElideRight
		}

		// More room before the buttons than between the rows.
		Item {
			width: parent.width
			height: Theme.sidebarPadding
		}

		Row {
			spacing: card.buttonGap

			DialogButton {
				id: restoreButton
				objectName: "restoreButton"
				small: true
				kind: DialogButton.Primary
				text: qsTr("Restore")
				enabled: !Workspace.restoreBusy
				onClicked: Workspace.answerRestore(true)
			}

			TextButton {
				objectName: "restoreIgnoreButton"
				text: qsTr("Ignore")
				height: restoreButton.height
				enabled: !Workspace.restoreBusy
				opacity: enabled ? 1 : Theme.disabledOpacity
				onClicked: Workspace.answerRestore(false)
			}
		}
	}
}
