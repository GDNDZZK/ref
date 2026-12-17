import QtQuick
import RefGui

// What the session is doing, how long this has gone on, how far its to-do list is, and how full its context window is.
// Always there, empty when idle, so that the conversation above does not shift.
Item {
	id: line

	// How full the context window is: past the size where compaction is recommended, or where it starts by itself.
	enum ContextLevel { Normal, Recommend, Auto }

	required property ChatSession session
	property int currentSeq: 0
	property bool readOnly: false

	// The to-do or position popup was closed by Esc: the keyboard goes back to the pane.
	signal todoDismissed()
	signal positionDismissed()
	signal jumpRequested(int seq)
	readonly property int lineHeight: 28
	readonly property int itemSpacing: 8
	readonly property int barWidth: 56
	readonly property int tipDelay: 600
	readonly property int barHeight: 5
	readonly property int tickWidth: 2
	readonly property string activity: session.activity
	readonly property bool working: activity === Activity.thinking || activity === Activity.running || activity === Activity.compacting
	readonly property bool retrying: activity === Activity.retrying
	readonly property bool waiting: activity === Activity.waitingPermission || activity === Activity.waitingQuestion
	readonly property real contextUsed: session.contextUsed
	readonly property real contextMax: session.contextMax
	readonly property real contextRatio: contextMax > 0 ? Math.min(1, contextUsed / contextMax) : 0
	readonly property int contextLevel: {
		if (session.contextAuto > 0 && contextUsed >= session.contextAuto)
			return StatusLine.ContextLevel.Auto
		if (session.contextRecommend > 0 && contextUsed >= session.contextRecommend)
			return StatusLine.ContextLevel.Recommend
		return StatusLine.ContextLevel.Normal
	}
	readonly property color contextColor: contextLevel === StatusLine.ContextLevel.Auto ? Theme.danger
		: contextLevel === StatusLine.ContextLevel.Recommend ? Theme.warning
		: Theme.accent
	readonly property color contextTextColor: contextLevel === StatusLine.ContextLevel.Auto ? Theme.dangerText
		: contextLevel === StatusLine.ContextLevel.Recommend ? Theme.warningText
		: Theme.textMuted
	readonly property real busyMs: session.busySince > 0 ? ticker.now - session.busySince : 0
	readonly property real shownFromMs: Format.msPerSecond

	readonly property string activityText: {
		switch (activity) {
		case Activity.thinking:
			return qsTr("Working")
		case Activity.running:
			return qsTr("Running tools")
		case Activity.compacting:
			return qsTr("Compacting context\u2026")
		case Activity.waitingPermission:
			return line.readOnly ? qsTr("Waiting for permission") : qsTr("Waiting for your permission")
		case Activity.waitingQuestion:
			return line.readOnly ? qsTr("Waiting for answer") : qsTr("Waiting for your answer")
		case Activity.retrying:
			return qsTr("Retrying in %1 (attempt %2): %3")
				.arg(Format.countdown(session.retryAt - ticker.now))
				.arg(session.retryAttempt)
				.arg(ToolInfo.firstLine(session.retryError))
		default:
			return ""
		}
	}

	height: lineHeight

	Ticker {
		id: ticker
		interval: Format.msPerSecond / 4
		running: line.activity !== Activity.idle
	}

	Flickable {
		id: flick
		anchors.fill: parent
		clip: true
		boundsBehavior: Flickable.StopAtBounds
		flickableDirection: Flickable.HorizontalFlick
		interactive: contentWidth > width
		contentWidth: track.width
		contentHeight: height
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

		Item {
			id: track
			readonly property bool hasLeft: line.activity !== Activity.idle
			readonly property bool hasRight: line.session.todoTotal > 0 || line.session.totalMessages > 0 || line.contextMax > 0
			readonly property real naturalWidth: leftRow.implicitWidth + (hasLeft && hasRight ? line.itemSpacing * 2 : 0) + trailing.implicitWidth
			width: Math.max(flick.width, naturalWidth)
			height: flick.height

			Row {
				id: leftRow
				anchors { left: parent.left; verticalCenter: parent.verticalCenter }
				spacing: line.itemSpacing

				Rectangle {
					id: dot
					anchors.verticalCenter: parent.verticalCenter
					visible: line.working
					width: Theme.statusDotSize
					height: Theme.statusDotSize
					radius: width / 2
					color: Theme.accent

					Pulse { target: dot; running: line.working }
				}
				Icon {
					anchors.verticalCenter: parent.verticalCenter
					visible: line.waiting
					name: line.activity === Activity.waitingQuestion ? "question" : "lock"
					color: Theme.warningText
				}
				Item {
					id: retryButton
					objectName: "retryNowButton"
					anchors.verticalCenter: parent.verticalCenter
					visible: line.retrying
					width: 22
					height: 22
					activeFocusOnTab: visible && !line.readOnly
					Accessible.role: line.readOnly ? Accessible.Graphic : Accessible.Button
					Accessible.name: qsTr("Click to retry now")
					Accessible.onPressAction: if (!line.readOnly) line.session.retryNow()
					Keys.onReturnPressed: event => {
						if (line.readOnly)
							return
						line.session.retryNow()
						event.accepted = true
					}
					Keys.onSpacePressed: event => {
						if (line.readOnly)
							return
						line.session.retryNow()
						event.accepted = true
					}

					Rectangle {
						anchors.fill: parent
						radius: width / 2
						color: retryHover.hovered ? Theme.surfaceHover : "transparent"
						border.width: retryButton.activeFocus ? 1 : 0
						border.color: Theme.accentText
						scale: retryTap.pressed ? Motion.pressedScaleButton : 1

						Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
						Behavior on scale { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
					}

					Icon {
						anchors.centerIn: parent
						name: "retry"
						size: 16
						color: Theme.warningText
					}

					HoverHandler {
						id: retryHover
						enabled: retryButton.visible && !line.readOnly
						cursorShape: line.readOnly ? Qt.ArrowCursor : Qt.PointingHandCursor
					}
					TapHandler {
						id: retryTap
						enabled: retryButton.visible && !line.readOnly
						onTapped: line.session.retryNow()
					}
					PlainToolTip {
						visible: retryHover.hovered
						delay: line.tipDelay
						text: qsTr("Click to retry now")
					}
				}
				ShimmerText {
					anchors.verticalCenter: parent.verticalCenter
					visible: line.working
					label: line.activityText
					color: line.activity === Activity.compacting ? Theme.accentText : Theme.textMuted
					running: visible
					font.pixelSize: Theme.smallFontSize
				}
				Text {
					textFormat: Text.PlainText
					anchors.verticalCenter: parent.verticalCenter
					visible: line.waiting || line.retrying
					text: line.activityText
					color: Theme.warningText
					font.pixelSize: Theme.smallFontSize

					HoverHandler { id: statusHover }
					PlainToolTip {
						visible: statusHover.hovered && line.retrying && line.session.retryError !== ""
						delay: line.tipDelay
						text: line.session.retryError
					}
				}
				Text {
					textFormat: Text.PlainText
					anchors.verticalCenter: parent.verticalCenter
					visible: line.activity !== Activity.idle && line.busyMs >= line.shownFromMs
					text: "\u00b7 " + Format.elapsed(line.busyMs)
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
				}
			}

			// The right end: the to-do list and the context meter, as in the terminal UI and the web.
			Row {
				id: trailing
				anchors { right: parent.right; verticalCenter: parent.verticalCenter }
				spacing: line.itemSpacing * 2

				TodoProgress {
					anchors.verticalCenter: parent.verticalCenter
					session: line.session
					maxWidth: Math.max(180, line.width / 2)
					bounds: line
					onDismissed: line.todoDismissed()
				}

				MessagePositionButton {
					anchors.verticalCenter: parent.verticalCenter
					session: line.session
					currentSeq: line.currentSeq
					bounds: line
					onJumpRequested: seq => line.jumpRequested(seq)
					onDismissed: line.positionDismissed()
				}

				Row {
					id: context
					anchors.verticalCenter: parent.verticalCenter
					spacing: line.itemSpacing
					visible: line.contextMax > 0

					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: Format.tokens(line.contextUsed) + " / " + Format.tokens(line.contextMax)
						color: line.contextTextColor
						font.pixelSize: Theme.smallFontSize
					}
					Rectangle {
						id: contextBar
						objectName: "contextBar"
						anchors.verticalCenter: parent.verticalCenter
						width: line.barWidth
						height: line.barHeight
						radius: height / 2
						color: Theme.border

						Rectangle {
							width: parent.width * line.contextRatio
							height: parent.height
							radius: parent.radius
							color: line.contextColor

							Behavior on width { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
							Behavior on color { ColorAnimation { duration: Motion.standard; easing.type: Motion.ease } }
						}

						Rectangle {
							objectName: "contextRecommendTick"
							anchors.verticalCenter: parent.verticalCenter
							z: 1
							width: line.tickWidth
							height: parent.height
							radius: width / 2
							color: Theme.warning
							visible: line.session.contextRecommend > 0 && line.session.contextRecommend < line.contextMax
							x: line.contextMax > 0
								? Math.max(0, Math.min(parent.width - width, parent.width * (line.session.contextRecommend / line.contextMax) - width / 2))
								: 0
						}
						Rectangle {
							objectName: "contextAutoTick"
							anchors.verticalCenter: parent.verticalCenter
							z: 1
							width: line.tickWidth
							height: parent.height
							radius: width / 2
							color: Theme.danger
							visible: line.session.contextAuto > 0 && line.session.contextAuto < line.contextMax
							x: line.contextMax > 0
								? Math.max(0, Math.min(parent.width - width, parent.width * (line.session.contextAuto / line.contextMax) - width / 2))
								: 0
						}
					}
					HoverHandler { id: contextHover }
					PlainToolTip {
						visible: contextHover.hovered
						delay: line.tipDelay
						text: qsTr("Context: %1 of %2 tokens. Compaction is recommended at %3 and automatic at %4.")
							.arg(Format.tokens(line.contextUsed))
							.arg(Format.tokens(line.contextMax))
							.arg(Format.tokens(line.session.contextRecommend))
							.arg(Format.tokens(line.session.contextAuto))
					}
				}
			}
		}
	}
}
