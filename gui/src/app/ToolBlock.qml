// Adapted from an early version of LightBlueCube/qutie
pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Layouts
import RefGui

// A tool call: its state, what it does and, on demand, its input and output. A call that
// waits for permission opens and asks for it in the card; one that waits to start can be
// run now or cancelled from the card.
Block {
	id: block

	required property string toolName
	required property string purpose
	required property string toolState
	required property string inputJson
	required property string rawInput // the arguments while they stream
	required property string output
	required property bool failed
	required property string callId
	required property string messageId
	required property real time
	required property real timeEnd
	required property real runAt
	required property bool expanded
	required property bool showAll
	required property var meta
	required property string liveOutput
	required property var warnings
	required property var permissionPreview
	required property var images
	required property var richBlocks

	readonly property var inputObject: ToolInfo.parse(inputJson)
	readonly property string rawDetail: ToolInfo.detail(toolName, inputObject)
	readonly property string detail: SessionTools.isSessionDetailTool(toolName)
		? SessionTools.detailFor(toolName, inputObject, output, meta, block.chat ? block.chat.knownSessions : null, rawDetail)
		: rawDetail
	readonly property bool hasContent: inputJson !== "" || rawInput !== "" || output !== "" || liveOutput !== "" || images.length > 0
	readonly property bool hasDetails: !alwaysOpen && hasContent
	readonly property bool awaitingPermission: toolState === ToolState.awaitingPermission
	readonly property bool delayed: toolState === ToolState.delayed
	readonly property bool needsAttention: awaitingPermission || delayed
	readonly property bool alwaysOpen: toolName === "todo" && ToolInfo.todos(inputObject).length > 0
	readonly property bool hasDiffPreview: (toolName === "edit" || toolName === "write") && Fields.stringOf(meta, "diff") !== ""
	readonly property bool hasQuestionSummary: toolName === "question" && ToolInfo.questionSummary(inputObject, meta).length > 0
	readonly property bool open: alwaysOpen || ((expanded || awaitingPermission) && hasDetails)
	readonly property bool inactive: toolState === ToolState.denied || toolState === ToolState.cancelled
	readonly property bool showsTime: columnWidth >= timeShownFromWidth

	readonly property int timeShownFromWidth: 560
	readonly property int headerHeight: 38
	readonly property int cardPadding: Theme.toolBodyPaddingX
	readonly property int itemSpacing: 10
	readonly property real attentionBorderOpacity: 0.6
	readonly property int tickInterval: 250 // ms between redraws of the clock texts
	readonly property string firstOutputLine: ToolInfo.firstLine(output)

	property bool ready: false
	folding: failureAnim.running || previewAnim.running || bodyAnim.running || permission.animating || delayAnim.running
	Component.onCompleted: ready = true

	// What the right end of the header says, and in which color.
	readonly property string statusText: {
		const took = timeEnd > 0 ? Format.duration(timeEnd - time) : ""
		switch (toolState) {
		case ToolState.streaming:
			return qsTr("writing\u2026")
		case ToolState.awaitingPermission:
			return qsTr("Needs permission")
		case ToolState.delayed:
			return qsTr("Runs in %1").arg(Format.countdown(runAt - ticker.now))
		case ToolState.running:
			return qsTr("running %1").arg(Format.elapsed(ticker.now - time))
		case ToolState.error:
			return took === "" ? qsTr("error") : qsTr("error %1").arg(took)
		case ToolState.denied:
			return qsTr("denied")
		case ToolState.cancelled:
			return qsTr("cancelled")
		default:
			return took
		}
	}
	readonly property color statusColor: {
		switch (toolState) {
		case ToolState.awaitingPermission:
		case ToolState.delayed:
			return Theme.warningText
		case ToolState.streaming:
		case ToolState.running:
			return Theme.accentText
		case ToolState.error:
			return Theme.dangerText
		default:
			return Theme.textMuted
		}
	}

	Ticker {
		id: ticker
		interval: block.tickInterval
		running: block.toolState === ToolState.running || block.delayed
	}

	Rectangle {
		id: card
		width: block.columnWidth
		height: header.height + sectionsViewport.totalHeight
		radius: Theme.radius
		color: hover.hovered && block.hasDetails ? Theme.surfaceHover : Theme.surface
		border.color: block.needsAttention ? Qt.alpha(Theme.warning, block.attentionBorderOpacity) : Theme.border

		Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }
		Behavior on border.color { ColorAnimation { duration: Motion.standard; easing.type: Motion.ease } }

		// Stays in view while the output scrolls past under it (Block.pinOffset).
		Item {
			id: header

			readonly property real offset: block.pinOffset(height)

			y: offset
			z: 1 // above the output
			width: parent.width
			height: block.headerHeight

			// Bottom divider while pinned; sectionsViewport clips body content below this line so stale opacity never bleeds through.
			Rectangle {
				readonly property real toEnd: card.height - header.offset - header.height

				anchors { left: parent.left; right: parent.right; leftMargin: card.border.width; rightMargin: card.border.width; bottom: parent.bottom }
				height: 1
				color: Theme.border
				visible: header.offset > 0 && toEnd > 0 // at rest, the body's divider is here
			}

			HoverHandler {
				id: hover
				cursorShape: block.hasDetails && !block.awaitingPermission ? Qt.PointingHandCursor : Qt.ArrowCursor
			}
			TapHandler {
				enabled: block.hasDetails && !block.awaitingPermission
				onTapped: {
					if (block.open && header.offset > 0)
						block.holdHeader(header.height)
					block.toggleExpanded()
				}
			}

			RowLayout {
				anchors { fill: parent; leftMargin: block.cardPadding; rightMargin: block.cardPadding }
				spacing: block.itemSpacing

				ToolStateSlot {
					toolState: block.toolState
					runAt: block.runAt
				}
				Icon {
					name: ToolInfo.icon(block.toolName)
					color: Theme.textMuted
				}
				Text {
					textFormat: Text.PlainText
					text: block.toolName
					color: block.inactive ? Theme.textMuted : Theme.text
					font.family: Theme.monoFamily
					font.pixelSize: Theme.codeFontSize
					font.bold: true
					font.strikeout: block.toolState === ToolState.denied
				}
				// The purpose keeps its words; the detail gets what is left.
				Item {
					Layout.fillWidth: true
					Layout.preferredWidth: 0
					Layout.fillHeight: true

					Text {
						textFormat: Text.PlainText
						id: purposeText
						anchors.verticalCenter: parent.verticalCenter
						width: Math.min(implicitWidth, parent.width)
						text: block.purpose
						elide: Text.ElideRight
						color: block.toolState === ToolState.cancelled ? Theme.textMuted : Theme.text
						font.pixelSize: Theme.codeFontSize
					}
					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						x: purposeText.visible && purposeText.text !== "" ? purposeText.width + block.itemSpacing : 0
						width: Math.max(0, parent.width - x)
						text: block.detail
						elide: Text.ElideRight
						color: Theme.textMuted
						font.family: Theme.monoFamily
						font.pixelSize: Theme.smallFontSize
					}
				}
				Text {
					textFormat: Text.PlainText
					text: block.statusText
					color: block.statusColor
					font.pixelSize: Theme.smallFontSize

					Behavior on color { ColorAnimation { duration: Motion.standard; easing.type: Motion.ease } }
				}
				Text {
					textFormat: Text.PlainText
					visible: block.showsTime
					text: Format.clock(block.time)
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
				}
				Chevron {
					rotation: block.open ? 90 : 0
					opacity: block.hasDetails ? 1 : 0

					Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
					Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
				}
			}
		}

		// Clips the sections below the pinned header so stale opacity never lets output bleed through it.
		Item {
			id: sectionsViewport

			readonly property real totalHeight: failure.height + previewBox.height + body.height + permission.height + delaySection.height

			y: header.offset + header.height
			width: parent.width
			height: Math.max(0, totalHeight - header.offset)
			clip: true

			Item {
				id: sections
				y: -header.offset
				width: parent.width
				height: sectionsViewport.totalHeight

				// Why a failed call failed, without opening the card.
				Item {
					id: failure

					readonly property bool shown: block.toolState === ToolState.error && !block.open && block.firstOutputLine !== ""

					y: 0
					width: parent.width
					height: shown ? 26 : 0
					clip: true

					Behavior on height {
						enabled: block.ready
						NumberAnimation { id: failureAnim; duration: Motion.standard; easing.type: Motion.ease }
					}
					Text {
						textFormat: Text.PlainText
						anchors { left: parent.left; leftMargin: block.cardPadding; right: parent.right; rightMargin: block.cardPadding; top: parent.top }
						text: "\u2514 " + block.firstOutputLine
						elide: Text.ElideRight
						color: Theme.dangerText
						font.family: Theme.monoFamily
						font.pixelSize: Theme.smallFontSize
					}
				}

				// Compact preview for edit/write diffs and answered questions while collapsed.
				Item {
					id: previewBox

					readonly property bool shown: !block.open && !block.awaitingPermission && (block.hasDiffPreview || block.hasQuestionSummary)
					property real openProgress: shown ? 1 : 0
					readonly property real contentHeight: previewLoader.item ? (previewLoader.item as Item).height : 0

					y: failure.height
					width: parent.width
					height: openProgress === 1 ? contentHeight : Math.round(contentHeight * openProgress)
					clip: true

					Behavior on openProgress {
						enabled: block.ready
						NumberAnimation { id: previewAnim; duration: Motion.standard; easing.type: Motion.ease }
					}

					Rectangle {
						readonly property real cornerRadius: Theme.radius
						readonly property real belowCornerCenter: Math.max(0, cornerRadius - previewBox.height)
						readonly property real inset: cornerRadius - Math.sqrt(cornerRadius * cornerRadius - belowCornerCenter * belowCornerCenter)

						visible: body.height === 0
						x: inset
						width: parent.width - 2 * inset
						height: 1
						color: Theme.border
					}

					Loader {
						id: previewLoader
						width: parent.width
						active: previewBox.shown || previewBox.openProgress > 0
						sourceComponent: block.hasDiffPreview ? diffPreviewComponent : (block.hasQuestionSummary ? questionPreviewComponent : null)
					}
				}

				Item {
					id: body
					objectName: "toolCardBody"

					property bool bodyLoaded: false
					property real openProgress: block.open && bodyLoaded ? 1 : 0
					readonly property real contentHeight: bodyLoader.item ? (bodyLoader.item as Item).height : 0

					y: failure.height + previewBox.height
					width: parent.width
					height: openProgress === 1 ? contentHeight : Math.round(contentHeight * openProgress)
					clip: true

					Behavior on openProgress {
						enabled: block.ready
						NumberAnimation {
							id: bodyAnim
							duration: Motion.standard
							easing.type: Motion.ease
							onRunningChanged: if (!running) block.releaseHeader()
						}
					}

					// While the body is shorter than the card's corner radius, the divider lies
					// within the rounded bottom corners; inset it to the arc so its ends do not
					// stick out past them. Collapsed, it matches the straight part of the bottom edge.
					Rectangle {
						readonly property real cornerRadius: Theme.radius
						readonly property real belowCornerCenter: Math.max(0, cornerRadius - body.height)
						readonly property real inset: cornerRadius - Math.sqrt(cornerRadius * cornerRadius - belowCornerCenter * belowCornerCenter)

						x: inset
						width: parent.width - 2 * inset
						height: 1
						color: Theme.border
					}

					// Kept while the body folds away, so it does not vanish before it closes.
					Loader {
						id: bodyLoader
						width: parent.width
						active: block.open || body.openProgress > 0

						sourceComponent: ToolBody {
							call: block
							onShowAllRequested: block.chat.model.toggleShowAll(block.index)
						}
						onLoaded: {
							if (!block.ready) {
								body.bodyLoaded = true
								return
							}
							Qt.callLater(() => {
								if (!bodyLoader || !bodyLoader.item || !block || !block.open)
									return
								body.bodyLoaded = true
							})
						}
						onActiveChanged: if (!active) body.bodyLoaded = false
					}
				}

				PermissionSection {
					id: permission
					y: failure.height + previewBox.height + body.height
					readOnly: block.readOnly
					input: block.inputObject
					open: block.awaitingPermission
					preview: block.permissionPreview
					othersWaiting: block.chat.permissionCount - 1
					onAnswered: (allow, always) => block.chat.permissionAnswered(block.callId, allow, always)
				}

				Item {
					id: delaySection

					readonly property int padding: 14
					readonly property int rowSpacing: 8
					readonly property int dividerHeight: 1
					readonly property int topGap: 2
					readonly property int bottomTrim: 4
					readonly property real contentHeight: delayRow.y + delayRow.height + padding - bottomTrim
					property real openProgress: !block.readOnly && block.delayed ? 1 : 0

					y: failure.height + previewBox.height + body.height + permission.height
					width: parent.width
					height: openProgress === 1 ? contentHeight : Math.round(contentHeight * openProgress)
					visible: height > 0
					enabled: !block.readOnly && block.delayed
					clip: true

					Behavior on openProgress {
						enabled: block.ready
						NumberAnimation { id: delayAnim; duration: Motion.standard; easing.type: Motion.ease }
					}

					Rectangle {
						width: parent.width
						height: delaySection.dividerHeight
						color: Theme.border
					}

					Row {
						id: delayRow
						x: delaySection.padding
						y: delaySection.dividerHeight + delaySection.rowSpacing + delaySection.topGap
						spacing: delaySection.rowSpacing

						PermissionButton {
							objectName: "toolDelayRunNowButton"
							iconName: "check"
							label: qsTr("Run now")
							keyName: Qt.platform.os === "osx" ? "⌘↵" : "Ctrl+↵"
							tint: Theme.success
							textTint: Theme.successText
							onClicked: block.chat.runNowRequested(block.callId)
						}
						PermissionButton {
							objectName: "toolDelayCancelButton"
							iconName: "close"
							label: qsTr("Cancel")
							keyName: "Esc"
							tint: Theme.danger
							textTint: Theme.dangerText
							onClicked: block.chat.cancelRequested()
						}
					}
				}
			}
		}
	}

	Component {
		id: diffPreviewComponent

		DiffBody {
			call: block
			preview: true
			onExpandRequested: if (!block.open && block.hasDetails && !block.awaitingPermission) block.toggleExpanded()
		}
	}

	Component {
		id: questionPreviewComponent

		QuestionBody {
			call: block
			preview: true
		}
	}
}
