import QtQuick
import RefGui

// Text with an angled multi-stop highlight sweep across the glyphs while work continues.
Item {
	id: shimmer

	property string label
	property color color: Theme.textMuted
	property color highlight: Theme.text
	property bool running: true
	property alias font: baseText.font

	readonly property int shimmerPeriod: 1600 // ms for one sweep
	readonly property bool active: running && visible && width > 0 && height > 0 && label !== ""
	property real phase: 0

	implicitWidth: baseText.implicitWidth
	implicitHeight: baseText.implicitHeight
	baselineOffset: baseText.baselineOffset

	Text {
		id: baseText
		anchors.fill: parent
		textFormat: Text.PlainText
		text: shimmer.label
		color: shimmer.color
		visible: !shimmer.active
	}

	FrameAnimation {
		running: shimmer.active
		onTriggered: {
			shimmer.phase = (shimmer.phase + frameTime * Format.msPerSecond / shimmer.shimmerPeriod) % 1
		}
	}

	ShimmerTextItem {
		id: shimmerItem
		anchors.fill: parent
		visible: shimmer.active
		text: shimmer.label
		font: baseText.font
		color: shimmer.color
		highlight: shimmer.highlight
		phase: shimmer.phase
		// Qt multiplies textureSize by effectiveDevicePixelRatio() in default mode while keeping paint() in logical coordinates.
		textureSize: Qt.size(Math.max(1, Math.ceil(width * Math.max(1, UiScale.factor))), Math.max(1, Math.ceil(height * Math.max(1, UiScale.factor))))
	}
}
