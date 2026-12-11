import QtQuick
import RefGui

// A small fact about a tool call: an exit code, a size, "truncated".
Rectangle {
	id: chip

	property alias text: label.text
	property color tint: Theme.textMuted // fill and border
	property color textTint: tint // label
	property real maxWidth: 0
	property int elideMode: Text.ElideRight

	implicitWidth: maxWidth > 0 ? Math.min(label.implicitWidth + 2 * 8, maxWidth) : (label.implicitWidth + 2 * 8)
	implicitHeight: 20
	radius: 4
	color: Qt.alpha(tint, 0.1)
	border.color: Qt.alpha(tint, 0.35)

	Text {
		textFormat: Text.PlainText
		id: label
		anchors.centerIn: parent
		width: chip.maxWidth > 0 ? Math.max(0, chip.implicitWidth - 2 * 8) : implicitWidth
		horizontalAlignment: Text.AlignHCenter
		elide: chip.maxWidth > 0 ? chip.elideMode : Text.ElideNone
		color: chip.textTint
		font.family: Theme.monoFamily
		font.pixelSize: Theme.microFontSize
	}
}
