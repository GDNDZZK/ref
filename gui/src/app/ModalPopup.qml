import QtQuick
import QtQuick.Controls
import RefGui

// The base of every popup of the app (dropdowns, menus, popovers). It pops in, draws no
// padding or background, and is modal behind a transparent overlay: a press outside closes it
// (per closePolicy) and reaches nothing beneath. A non-modal Popup instead dims the window with
// the style's modeless overlay, looks modal, and lets that press hit the control under it.
// No exit transition: a modal popup goes on swallowing presses and keys until its exit
// transition ends, which would leave the controls beneath dead for the whole fade-out.
Popup {
	padding: 0
	modal: true
	Overlay.modal: Rectangle { color: "transparent" }
	background: null

	enter: Transition {
		NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Motion.quick; easing.type: Motion.ease }
		NumberAnimation { property: "scale"; from: Motion.popScale; to: 1; duration: Motion.quick; easing.type: Motion.ease }
	}
}
