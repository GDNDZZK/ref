import QtQuick
import RefGui

// The tag row under the text: the shell pill, then agent, model and variant, and the hint that
// a second Esc interrupts. The values come from the backend; clicking only asks for a change.
Item {
	id: tags

	required property ComposerModel model
	readonly property int chipGap: 4
	readonly property int hintGap: 12

	signal agentClicked()
	signal modelClicked()
	signal variantClicked()
	signal attachClicked()

	implicitHeight: 28
	clip: true

	Flickable {
		id: flick
		anchors { left: parent.left; top: parent.top; bottom: parent.bottom }
		readonly property real hintReserve: tags.model.interruptArmed
			? Math.min(hintText.implicitWidth, Math.max(80, Math.floor(tags.width * 0.45))) + tags.hintGap
			: 0
		width: Math.min(row.implicitWidth, Math.max(0, tags.width - hintReserve))
		contentWidth: row.implicitWidth
		contentHeight: height
		clip: true
		boundsBehavior: Flickable.StopAtBounds
		flickableDirection: Flickable.HorizontalFlick
		interactive: contentWidth > width
		onContentWidthChanged: contentX = Math.max(0, Math.min(contentX, Math.max(0, contentWidth - width)))
		onWidthChanged: contentX = Math.max(0, Math.min(contentX, Math.max(0, contentWidth - width)))

		function handleWheel(event) {
			const delta = event.pixelDelta.x !== 0
				? event.pixelDelta.x
				: (event.angleDelta.x !== 0
					? event.angleDelta.x
					: ((event.modifiers & Qt.ShiftModifier) !== 0 || Math.abs(event.angleDelta.y) > 0 ? event.angleDelta.y : 0))
			if (delta === 0) {
				event.accepted = false
				return
			}
			const maxX = Math.max(0, flick.contentWidth - flick.width)
			const step = event.pixelDelta.x !== 0 ? -delta : -delta / 120 * 48
			flick.contentX = Math.max(0, Math.min(maxX, flick.contentX + step))
			event.accepted = true
		}

		WheelHandler {
			target: null
			orientation: Qt.Horizontal
			enabled: flick.contentWidth > flick.width
			acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
			onWheel: event => flick.handleWheel(event)
		}

		WheelHandler {
			target: null
			orientation: Qt.Vertical
			enabled: flick.contentWidth > flick.width
			acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
			onWheel: event => {
				if (event.pixelDelta.x === 0 && event.angleDelta.x === 0)
					flick.handleWheel(event)
			}
		}

		Row {
			id: row
			spacing: tags.chipGap
			height: parent.height

			ComposerChip {
				id: shellChip
				anchors.verticalCenter: parent.verticalCenter
				iconName: "terminal"
				iconColor: Theme.shellBorder
				labelColor: Theme.shellBorder
				label: tags.model.shellMode ? qsTr("Shell") : ""
				clickable: false
			}

			ComposerChip {
				id: agentChip
				anchors.verticalCenter: parent.verticalCenter
				iconName: "agent"
				iconColor: Theme.agentColor(tags.model.agentColor, tags.model.agentIndex)
				label: tags.model.agentName
				tip: qsTr("Agent (Tab)")
				onClicked: tags.agentClicked()
			}

			ComposerChip {
				id: modelChip
				anchors.verticalCenter: parent.verticalCenter
				iconName: "model"
				label: tags.model.agentName === "" ? "" : tags.model.modelName
				tip: tags.model.modelDescription === "" ? qsTr("Model") : qsTr("Model: %1").arg(tags.model.modelDescription)
				widthLimit: Math.min(maxWidth, Math.max(96, Math.floor(tags.width - shellChip.implicitWidth - agentChip.implicitWidth - variantChip.implicitWidth - attachButton.implicitWidth - 4 * tags.chipGap)))
				onClicked: tags.modelClicked()
			}

			ComposerChip {
				id: variantChip
				anchors.verticalCenter: parent.verticalCenter
				iconName: "variant"
				label: tags.model.variantAvailable ? (tags.model.variant === "" ? qsTr("default") : tags.model.variant) : ""
				tip: qsTr("Variant")
				onClicked: tags.variantClicked()
			}

			Rectangle {
				id: attachButton
				objectName: "composerAttachImageButton"
				anchors.verticalCenter: parent.verticalCenter
				implicitWidth: 28
				implicitHeight: 28
				radius: height / 2
				color: attachHover.hovered ? Theme.surfaceHover : "transparent"

				Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				Icon {
					anchors.centerIn: parent
					name: "image"
					size: 16
					color: attachHover.hovered ? Theme.text : Theme.textMuted

					Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
				}

				HoverHandler {
					id: attachHover
					cursorShape: Qt.PointingHandCursor
				}
				TapHandler { onTapped: tags.attachClicked() }

				PlainToolTip {
					visible: attachHover.hovered
					text: qsTr("Attach image")
					delay: 600
				}

				Accessible.role: Accessible.Button
				Accessible.name: qsTr("Attach image")
				Accessible.onPressAction: tags.attachClicked()
			}
		}
	}

	Text {
		id: hintText
		textFormat: Text.PlainText
		anchors { left: flick.right; leftMargin: tags.hintGap; verticalCenter: parent.verticalCenter }
		width: Math.max(0, tags.width - flick.width - tags.hintGap)
		text: qsTr("Press Esc again to interrupt")
		color: Theme.text
		font.pixelSize: Theme.smallFontSize
		elide: Text.ElideRight
		opacity: tags.model.interruptArmed ? 1 : 0
		visible: opacity > 0

		Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
	}
}
