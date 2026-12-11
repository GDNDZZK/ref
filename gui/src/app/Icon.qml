import QtQuick
import RefGui

// A line icon from assets/icons in one colour. Always shown at its grid size (16 or 20 logical
// pixels, never scaled): the strokes are aligned to device pixels at that size only. Place it
// at whole logical pixels, for example by centring in an even-sized parent.
Image {
	id: icon

	required property string name // File name without the set suffix, e.g. "check"; empty shows nothing
	property int size: 16 // The set: 16 or 20
	property color color: Theme.text

	// Hex without '#': the provider takes it from the URL, where '#' would start a fragment.
	readonly property string colorHex: String(color).replace("#", "")

	// image:// URLs without a .svg extension are not treated as scalable by Qt, so sourceSize must include Screen.devicePixelRatio.
	readonly property real effectiveDpr: Math.max(1, (Screen.devicePixelRatio || 1) * UiScale.factor)
	readonly property int pixelSize: Math.max(1, Math.round(size * effectiveDpr))

	implicitWidth: size
	implicitHeight: size
	width: size
	height: size
	sourceSize: Qt.size(pixelSize, pixelSize)
	source: name === "" ? "" : "image://icons/" + name + "-" + size + "?color=" + colorHex
	fillMode: Image.Stretch
	smooth: true
}
