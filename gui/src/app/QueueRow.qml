import QtQuick
import QtQuick.Layouts
import RefGui

// One prompt in the QueueStrip: its text, what it carries, and a button to take it back.
Item {
	id: row

	required property int index
	required property string text
	required property int imageCount
	required property string sender
	required property string senderId
	required property string senderName
	required property bool removable
	required property bool removing

	// Set by the strip.
	property int rowHeight: 0
	property int rowPadding: 0
	property int iconSize: 0
	property real removingOpacity: 1
	property bool readOnly: false
	property var knownSessions: ({})
	readonly property string senderText: senderId !== ""
		? qsTranslate("refgui::composer", "from %1").arg(SessionTools.displayLabel(knownSessions, senderId, senderName))
		: sender

	// Driven only by ListView.onAdd / onRemove so scroll-created delegates start at full height.
	property real heightScale: 1
	property real enterOpacity: 1
	property real baseOpacity: removing ? row.removingOpacity : 1

	signal withdrawRequested()

	width: ListView.view ? ListView.view.width : 0
	height: row.rowHeight * heightScale
	opacity: baseOpacity * enterOpacity
	clip: true

	Behavior on baseOpacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }

	ListView.onAdd: addAnimation.restart()
	// The row stays until the animation has folded it away.
	ListView.onRemove: {
		addAnimation.stop()
		const view = row.ListView.view
		if (!view || y + height <= view.contentY || y >= view.contentY + view.height)
			return
		removeAnimation.restart()
	}

	ParallelAnimation {
		id: addAnimation
		NumberAnimation { target: row; property: "heightScale"; from: 0; to: 1; duration: Motion.standard; easing.type: Motion.ease }
		NumberAnimation { target: row; property: "enterOpacity"; from: 0; to: 1; duration: Motion.standard; easing.type: Motion.ease }
	}
	SequentialAnimation {
		id: removeAnimation
		PropertyAction { target: row; property: "ListView.delayRemove"; value: true }
		ParallelAnimation {
			NumberAnimation { target: row; property: "heightScale"; to: 0; duration: Motion.standard; easing.type: Motion.ease }
			NumberAnimation { target: row; property: "enterOpacity"; to: 0; duration: Motion.standard; easing.type: Motion.ease }
		}
		PropertyAction { target: row; property: "ListView.delayRemove"; value: false }
	}

	Rectangle {
		visible: row.index > 0
		width: parent.width
		height: 1
		color: Theme.border
	}

	RowLayout {
		anchors { fill: parent; leftMargin: row.rowPadding; rightMargin: row.rowPadding }
		spacing: 8

		Icon { name: "clock"; size: row.iconSize; color: Theme.textMuted }

		Text {
			textFormat: Text.PlainText
			Layout.fillWidth: true
			text: row.text.replace(/\s+/g, " ")
			color: Theme.text
			font.pixelSize: Theme.smallFontSize
			elide: Text.ElideRight
		}

		RowLayout {
			visible: row.imageCount > 0
			spacing: 4
			Icon { name: "image"; size: row.iconSize; color: Theme.textMuted }
			Text {
				textFormat: Text.PlainText
				text: row.imageCount
				color: Theme.textMuted
				font.pixelSize: Theme.smallFontSize
			}
		}

		Text {
			textFormat: Text.PlainText
			visible: row.senderText !== ""
			text: row.senderText
			color: Theme.textMuted
			font.pixelSize: Theme.smallFontSize
		}

		Item {
			id: recall
			visible: !row.readOnly && row.removable
			enabled: !row.readOnly && !row.removing
			implicitWidth: recallRow.implicitWidth
			implicitHeight: recallRow.implicitHeight

			Row {
				id: recallRow
				spacing: 4
				Icon { name: "recall"; size: row.iconSize; color: recallLabel.color }
				Text {
					id: recallLabel
					textFormat: Text.PlainText
					anchors.verticalCenter: parent.verticalCenter
					text: qsTr("Remove")
					color: recallHover.hovered ? Theme.text : Theme.textMuted
					font.pixelSize: Theme.smallFontSize

					Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
				}
			}

			HoverHandler {
				id: recallHover
				cursorShape: Qt.PointingHandCursor
			}
			TapHandler { onTapped: row.withdrawRequested() }

			Accessible.role: Accessible.Button
			Accessible.name: qsTr("Remove from the queue")
			Accessible.onPressAction: row.withdrawRequested()
		}
	}
}
