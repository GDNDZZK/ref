pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls.Basic
import RefGui

// Current message position ("N / M") on the status line. A click opens a popup to jump to any message.
Item {
	id: root

	required property ChatSession session
	required property Item bounds
	property int currentSeq: 0

	signal jumpRequested(int seq)
	signal dismissed()

	readonly property int popupWidth: 248
	readonly property int popupGap: 6
	readonly property int popupPadding: 10
	readonly property int inputHeight: 28
	readonly property int displaySeq: session.totalMessages > 0
		? (currentSeq > 0 ? Math.min(currentSeq, session.totalMessages) : session.totalMessages)
		: 0

	visible: session.totalMessages > 0
	implicitWidth: label.implicitWidth
	implicitHeight: label.implicitHeight

	onSessionChanged: popup.close()
	onVisibleChanged: if (!visible) popup.close()

	Text {
		id: label
		textFormat: Text.PlainText
		text: root.displaySeq + " / " + root.session.totalMessages
		color: hover.hovered || popup.opened ? Theme.text : Theme.textMuted
		font { family: Theme.monoFamily; pixelSize: Theme.smallFontSize }

		Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
	}

	HoverHandler { id: hover; cursorShape: Qt.PointingHandCursor }
	TapHandler { onTapped: popup.opened ? popup.close() : popup.open() }
	Accessible.role: Accessible.Button
	Accessible.name: qsTr("Message %1 of %2").arg(root.displaySeq).arg(root.session.totalMessages)
	Accessible.onPressAction: popup.opened ? popup.close() : popup.open()

	Popup {
		id: popup
		objectName: "messagePositionPopup"
		readonly property real uiScale: UiScale.factor

		parent: root
		y: -popupInner.height - root.popupGap
		width: popupInner.width * uiScale
		height: popupInner.height * uiScale
		padding: 0
		focus: true
		closePolicy: Popup.CloseOnPressOutsideParent
		background: null

		enter: Transition {
			NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Motion.quick; easing.type: Motion.ease }
			NumberAnimation { property: "scale"; from: Motion.popScale; to: 1; duration: Motion.quick; easing.type: Motion.ease }
		}
		exit: Transition {
			NumberAnimation { property: "opacity"; to: 0; duration: Motion.quick; easing.type: Motion.ease }
		}

		onAboutToShow: {
			const leftLimit = root.mapFromItem(root.bounds, 0, 0).x
			const rightLimit = leftLimit + root.bounds.width - popupInner.width
			x = Math.max(leftLimit, Math.min(rightLimit, root.width - popupInner.width))
		}
		onOpened: {
			jumpInput.text = String(root.displaySeq)
			jumpInput.selectAll()
			jumpInput.forceActiveFocus()
		}

		readonly property int currentSeqValue: {
			const raw = jumpInput.text.trim()
			const parsed = raw !== "" && /^\d+$/.test(raw) ? Number(raw) : NaN
			if (Number.isInteger(parsed) && parsed >= 1 && parsed <= root.session.totalMessages)
				return parsed
			return root.displaySeq > 0 ? root.displaySeq : 1
		}

		function stepInput(delta) {
			if (root.session.totalMessages <= 0)
				return
			const next = Math.max(1, Math.min(root.session.totalMessages, currentSeqValue + delta))
			jumpInput.text = String(next)
			jumpInput.cursorPosition = jumpInput.text.length
		}

		function commitJump() {
			const raw = jumpInput.text.trim()
			const parsed = raw !== "" ? Number(raw) : NaN
			if (!Number.isInteger(parsed) || parsed < 1 || parsed > root.session.totalMessages)
				return
			popup.close()
			root.jumpRequested(parsed)
			root.dismissed()
		}

		contentItem: Item {
			focus: true

			Keys.onEscapePressed: {
				popup.close()
				root.dismissed()
			}

			Item {
				id: popupInner
				width: Math.min(root.popupWidth, root.bounds.width)
				height: popupCol.implicitHeight + 2 * root.popupPadding
				transformOrigin: Item.TopLeft
				scale: popup.uiScale

				Rectangle {
					anchors.fill: parent
					radius: Theme.radius
					color: Theme.surface
					border.color: Theme.border
				}

				Column {
					id: popupCol
					anchors { left: parent.left; right: parent.right; top: parent.top; margins: root.popupPadding }
					spacing: 8

					Text {
						textFormat: Text.PlainText
						width: parent.width
						text: qsTr("Go to message (1–%1)").arg(root.session.totalMessages)
						color: Theme.textMuted
						font { pixelSize: Theme.smallFontSize; bold: true }
						elide: Text.ElideRight
					}

					Row {
						width: parent.width
						spacing: 6

						CircleButton {
							id: decButton
							objectName: "jumpToMessageDecButton"
							anchors.verticalCenter: parent.verticalCenter
							implicitWidth: root.inputHeight
							implicitHeight: root.inputHeight
							enabled: popup.currentSeqValue > 1
							opacity: enabled ? 1 : Theme.disabledOpacity
							Accessible.name: qsTr("Message number") + " (−)"
							onClicked: popup.stepInput(-1)

							Text {
								textFormat: Text.PlainText
								anchors.centerIn: parent
								text: "−"
								color: Theme.text
								font { pixelSize: Theme.fontSize; bold: true }
							}
						}

						Rectangle {
							width: Math.max(0, parent.width - decButton.width - incButton.width - 2 * parent.spacing)
							height: root.inputHeight
							radius: Theme.radiusSmall
							color: Theme.background
							border.color: jumpInput.activeFocus ? Theme.accentText : Theme.border

							Behavior on border.color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

							TapHandler { onTapped: jumpInput.forceActiveFocus() }

							TextInput {
								id: jumpInput
								objectName: "jumpToMessageInput"
								anchors { fill: parent; leftMargin: 8; rightMargin: 8 }
								horizontalAlignment: TextInput.AlignRight
								verticalAlignment: TextInput.AlignVCenter
								color: Theme.text
								selectionColor: Theme.selection
								selectedTextColor: Theme.text
								font { family: Theme.monoFamily; pixelSize: Theme.secondaryFontSize }
								clip: true
								selectByMouse: true
								validator: IntValidator { bottom: 1; top: Math.max(1, root.session.totalMessages) }
								Accessible.name: qsTr("Message number")
								onAccepted: popup.commitJump()
								Keys.onUpPressed: event => {
									popup.stepInput(1)
									event.accepted = true
								}
								Keys.onDownPressed: event => {
									popup.stepInput(-1)
									event.accepted = true
								}
								Keys.onEscapePressed: event => {
									popup.close()
									root.dismissed()
									event.accepted = true
								}
							}
						}

						CircleButton {
							id: incButton
							objectName: "jumpToMessageIncButton"
							anchors.verticalCenter: parent.verticalCenter
							implicitWidth: root.inputHeight
							implicitHeight: root.inputHeight
							enabled: popup.currentSeqValue < root.session.totalMessages
							opacity: enabled ? 1 : Theme.disabledOpacity
							Accessible.name: qsTr("Message number") + " (+)"
							onClicked: popup.stepInput(1)

							Text {
								textFormat: Text.PlainText
								anchors.centerIn: parent
								text: "+"
								color: Theme.text
								font { pixelSize: Theme.fontSize; bold: true }
							}
						}
					}

					Item {
						width: parent.width
						height: Math.max(quickRow.implicitHeight, goButton.implicitHeight)

						Row {
							id: quickRow
							anchors { left: parent.left; verticalCenter: parent.verticalCenter }
							spacing: 6

							TextButton {
								objectName: "jumpToFirstButton"
								anchors.verticalCenter: parent.verticalCenter
								text: qsTr("Top")
								onClicked: {
									popup.close()
									root.jumpRequested(1)
									root.dismissed()
								}
							}

							TextButton {
								objectName: "jumpToLatestButton"
								anchors.verticalCenter: parent.verticalCenter
								text: qsTr("Bottom")
								onClicked: {
									popup.close()
									root.jumpRequested(root.session.totalMessages)
									root.dismissed()
								}
							}
						}

						DialogButton {
							id: goButton
							objectName: "jumpToMessageGoButton"
							anchors { right: parent.right; verticalCenter: parent.verticalCenter }
							kind: DialogButton.Primary
							small: true
							text: qsTr("Go")
							onClicked: popup.commitJump()
						}
					}
				}
			}
		}
	}
}
