import QtQuick
import QtQuick.Controls
import RefGui

// Vertical scroll bar in the theme's colors; the handle shows while scrolling.
ScrollBar {
	id: bar

	property bool scrollActive: false
	readonly property bool handleShown: (bar.active || bar.hovered || bar.scrollActive) && bar.size < 1

	policy: ScrollBar.AsNeeded

	contentItem: ScrollHandle {
		id: handle
		implicitWidth: bar.orientation === Qt.Vertical ? thickness : 0
		implicitHeight: bar.orientation === Qt.Horizontal ? thickness : 0
		pressed: bar.pressed
		opacity: 0

		Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

		states: State {
			name: "shown"
			when: bar.handleShown
			PropertyChanges { handle.opacity: 1 }
		}
		transitions: [
			Transition {
				to: "shown"
				NumberAnimation { target: handle; property: "opacity"; duration: Motion.quick; easing.type: Motion.ease }
			},
			Transition {
				from: "shown"
				SequentialAnimation {
					PauseAnimation { duration: Motion.slow }
					NumberAnimation { target: handle; property: "opacity"; duration: Motion.standard; easing.type: Motion.ease }
				}
			}
		]
	}
}
