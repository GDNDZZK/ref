import QtQuick
import RefGui

// An answer to a permission request: icon, label and the key that gives it.
Item {
	id: button

	required property string iconName
	required property string label
	property string keyName: ""
	required property color tint // hover and pressed fill, border
	required property color textTint // icon, key cap

	signal clicked()

	readonly property int buttonHeight: 30
	readonly property int innerPadding: 10
	readonly property int innerSpacing: 6
	readonly property real borderOpacity: 0.5
	readonly property real hoverOpacity: 0.12
	readonly property real pressedOpacity: 0.22
	readonly property int keyCapSize: 18

	implicitWidth: content.width + 2 * innerPadding
	implicitHeight: buttonHeight

	Rectangle {
		anchors.fill: parent
		radius: Theme.radiusSmall
		color: Qt.alpha(button.tint, tap.pressed ? button.pressedOpacity : hover.hovered ? button.hoverOpacity : 0)
		border.color: Qt.alpha(button.tint, button.borderOpacity)

		Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
	}

	Row {
		id: content
		anchors.centerIn: parent
		spacing: button.innerSpacing

		Icon {
			anchors.verticalCenter: parent.verticalCenter
			name: button.iconName
			color: button.textTint
		}
		Text {
			textFormat: Text.PlainText
			anchors.verticalCenter: parent.verticalCenter
			text: button.label
			color: Theme.text
			font.pixelSize: Theme.compactFontSize
		}
		Rectangle {
			visible: button.keyName !== ""
			anchors.verticalCenter: parent.verticalCenter
			width: Math.max(button.keyCapSize, keyCapText.implicitWidth + 10)
			height: button.keyCapSize
			radius: 4
			color: "transparent"
			border.color: button.textTint

			Text {
				id: keyCapText
				textFormat: Text.PlainText
				anchors.centerIn: parent
				text: button.keyName
				color: button.textTint
				font.family: Theme.monoFamily
				font.pixelSize: Theme.microFontSize
			}
		}
	}

	HoverHandler { id: hover; cursorShape: Qt.PointingHandCursor }
	TapHandler { id: tap; onTapped: button.clicked() }
	Accessible.role: Accessible.Button
	Accessible.name: label
	Accessible.onPressAction: clicked()
}
