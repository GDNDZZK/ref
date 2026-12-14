pragma ComponentBehavior: Bound
// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import RefGui

// A user-role message. A message that opens a turn sits below a divider that separates
// it from the previous reply; so do all but the first, except those the harness or a
// shell command added in the middle of a turn. Short messages hug their text.
//
// What the message is shows in its bubble: the user's own is tinted, messages from other
// sessions carry an info bar and a header with a clickable source link and collapsible
// rich body, reminders and shell output a warning bar. The summary that replaces the
// history after a compaction is a divider with a pill that unfolds it.
Block {
	id: block

	required property string messageId
	required property bool opensTurn
	required property string source
	required property string sender
	required property string senderId
	required property string peerMessageId
	required property real time
	required property bool expanded
	required property var richBlocks
	required property bool followedByReasoning

	readonly property bool isCompaction: source === MessageSource.compaction
	readonly property bool isShell: source === MessageSource.shell
	readonly property bool isSessionMessage: source === MessageSource.peer || source === MessageSource.spawn
	readonly property string resolvedSenderId: isSessionMessage && block.chat ? block.chat.resolveSessionId(block.senderId) : ""
	readonly property bool hasSessionLink: isSessionMessage && resolvedSenderId !== ""
	readonly property bool canJumpToSender: hasSessionLink && sender !== ""
	readonly property bool hasMarker: source !== MessageSource.human && !isCompaction
	readonly property int markerBarWidth: 3
	readonly property int markerGap: 10
	readonly property int headerGap: 6
	readonly property string senderTemplate: source === MessageSource.peer
		? qsTr("message from \"%1\"")
		: (source === MessageSource.spawn ? qsTr("created by \"%1\"") : "")
	readonly property int senderPlaceholderIndex: senderTemplate.indexOf("%1")
	readonly property string senderPrefix: senderPlaceholderIndex >= 0
		? senderTemplate.slice(0, senderPlaceholderIndex)
		: senderTemplate
	readonly property string senderSuffix: senderPlaceholderIndex >= 0
		? senderTemplate.slice(senderPlaceholderIndex + 2)
		: ""
	property bool ready: false
	folding: summaryAnim.running || sessionBodyAnim.running
	defaultBottomGap: (isCompaction || (isSessionMessage && followedByReasoning)) ? Theme.sessionMessageAfterGap : Theme.blockSpacing
	function ensureSenderLookup() {
		if (isSessionMessage && senderId !== "" && !hasSessionLink && block.chat && typeof block.chat.requestSessionLookup === "function")
			block.chat.requestSessionLookup(senderId)
	}

	Component.onCompleted: {
		ready = true
		ensureSenderLookup()
	}
	onSenderIdChanged: ensureSenderLookup()
	onIsSessionMessageChanged: ensureSenderLookup()
	Connections {
		target: block.chat
		function onKnownSessionsChanged() {
			block.ensureSenderLookup()
		}
	}
	CopiedFlag { id: sessionCopied }

	// Who the message is from, as its header says it, by source.
	readonly property var markers: ({
		[MessageSource.peer]: { title: qsTr("message from \"%1\"").arg(sender), icon: "chat-send", color: Theme.info, textColor: Theme.infoText },
		[MessageSource.spawn]: { title: qsTr("created by \"%1\"").arg(sender), icon: "chat-plus", color: Theme.info, textColor: Theme.infoText },
		[MessageSource.shell]: { title: qsTr("shell"), icon: "terminal", color: Theme.warning, textColor: Theme.warningText },
		[MessageSource.reminder]: { title: qsTr("reminder"), icon: "retry", color: Theme.warning, textColor: Theme.warningText }
	})
	readonly property var marker: markers[source] ?? { title: "", icon: "", color: Theme.warning, textColor: Theme.warningText }

	// The bubble fill by what the message is.
	function bubbleColor() {
		if (isShell)
			return Theme.codeBackground
		return hasMarker ? Theme.surface : Theme.userBubble
	}

	// Draws the divider across only for a freshly sent message.
	onAdded: if (opensTurn) dividerGrow.restart()

	Column {
		width: block.columnWidth
		spacing: Theme.turnGap

		Rectangle {
			id: divider
			visible: block.opensTurn
			width: parent.width
			height: 1
			color: Theme.border

			transform: Scale {
				id: dividerScale
				origin.x: 0
				xScale: 1
			}

			NumberAnimation {
				id: dividerGrow
				target: dividerScale
				property: "xScale"
				from: 0
				to: 1
				duration: Motion.slow
				easing.type: Motion.ease
			}
		}

		// The compaction divider: a line on both sides of a pill.
		Item {
			id: compaction

			readonly property int pillHeight: 28
			readonly property int pillPadding: 12

			visible: block.isCompaction
			width: parent.width
			height: pillHeight

			Rectangle {
				anchors { left: parent.left; right: pill.left; verticalCenter: parent.verticalCenter }
				height: 1
				color: Theme.border
			}
			Rectangle {
				anchors { left: pill.right; right: parent.right; verticalCenter: parent.verticalCenter }
				height: 1
				color: Theme.border
			}

			Rectangle {
				id: pill
				anchors.centerIn: parent
				width: pillRow.width + 2 * compaction.pillPadding
				height: compaction.pillHeight
				radius: height / 2
				color: pillHover.hovered ? Theme.surfaceHover : Theme.background
				border.color: Theme.border

				Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				Row {
					id: pillRow
					anchors.centerIn: parent
					spacing: 6

					Icon {
						anchors.verticalCenter: parent.verticalCenter
						name: "history"
						size: 16
						color: Theme.accentText
					}
					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: qsTr("Context compacted")
						color: Theme.accentText
						font.pixelSize: Theme.compactFontSize
						font.bold: true
					}
					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: Format.clock(block.time)
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
					}
					Chevron {
						anchors.verticalCenter: parent.verticalCenter
						rotation: block.expanded ? 90 : 0
						Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
					}
				}

				HoverHandler { id: pillHover; cursorShape: Qt.PointingHandCursor }
				TapHandler { onTapped: block.toggleExpanded() }
				Accessible.role: Accessible.Button
				Accessible.name: qsTr("Context compacted")
			}

			MetaAction {
				anchors { right: parent.right; verticalCenter: parent.verticalCenter }
				iconName: "copy"
				label: qsTr("Copy")
				opacity: pillHover.hovered || hovered ? 1 : 0
				onTriggered: block.chat.copyRequested(block.messageId)

				Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
			}
		}

		// The summary, unfolded under the divider.
		Item {
			id: summary

			readonly property int barWidth: 2
			readonly property int textGap: 12
			property real openProgress: block.isCompaction && block.expanded ? 1 : 0
			readonly property real contentHeight: summaryLoader.item ? (summaryLoader.item as Item).height : 0

			visible: block.isCompaction && (block.expanded || openProgress > 0)
			width: parent.width
			height: openProgress === 1 ? contentHeight : Math.round(contentHeight * openProgress)
			clip: true

			Behavior on openProgress {
				enabled: block.ready
				NumberAnimation { id: summaryAnim; duration: Motion.standard; easing.type: Motion.ease }
			}

			Loader {
				id: summaryLoader
				width: parent.width
				active: block.isCompaction && (block.expanded || summary.openProgress > 0)

				sourceComponent: Item {
					width: summaryLoader.width
					height: summaryContent.height

					Rectangle {
						width: summary.barWidth
						height: summaryContent.height
						radius: width / 2
						color: Theme.accent
					}
					RichContent {
						id: summaryContent
						x: summary.barWidth + summary.textGap
						contentWidth: parent.width - x
						segments: block.richBlocks
						textColor: Theme.textMuted
						fontSize: Theme.compactFontSize
						onImageClicked: image => {
							if (block.chat)
								block.chat.imageClicked(image)
						}
					}
				}
			}
		}

		Rectangle {
			id: bubble

			readonly property int horizontalPadding: 14
			readonly property int verticalPadding: 9
			readonly property real markerIndent: block.hasMarker ? block.markerBarWidth + block.markerGap : 0
			readonly property real contentWidth: Math.max(0, block.columnWidth - 2 * horizontalPadding - markerIndent)
			readonly property real textWidth: Math.max(message.width, markerRow.visible ? markerRow.width : 0)

			visible: !block.isCompaction
			width: block.isSessionMessage ? block.columnWidth : (markerIndent + textWidth + 2 * horizontalPadding)
			height: block.isSessionMessage
				? (sessionHeader.height + sessionBody.height + 2 * verticalPadding)
				: ((markerRow.visible ? markerRow.height + block.headerGap : 0) + message.height + 2 * verticalPadding)
			radius: Theme.radiusLarge
			color: block.bubbleColor()
			border.color: block.hasMarker ? Theme.border : Theme.userBubbleBorder

			Rectangle {
				visible: block.hasMarker
				x: bubble.horizontalPadding
				y: bubble.verticalPadding
				width: block.markerBarWidth
				height: Math.max(0, bubble.height - 2 * bubble.verticalPadding)
				radius: width / 2
				color: block.marker.color
			}

			Row {
				id: markerRow
				visible: block.hasMarker && !block.isSessionMessage
				x: bubble.horizontalPadding + bubble.markerIndent
				y: bubble.verticalPadding
				spacing: 6

				Icon {
					anchors.verticalCenter: parent.verticalCenter
					name: block.marker.icon
					size: 16
					color: block.marker.textColor
				}
				Text {
					textFormat: Text.PlainText
					anchors.verticalCenter: parent.verticalCenter
					text: block.marker.title
					color: block.marker.textColor
					font.pixelSize: Theme.smallFontSize
					font.bold: true
				}
			}

			ProseText {
				id: message
				visible: !block.isCompaction && !block.isSessionMessage
				x: bubble.horizontalPadding + bubble.markerIndent
				y: bubble.verticalPadding + (markerRow.visible ? markerRow.height + block.headerGap : 0)
				width: Math.min(implicitWidth, bubble.contentWidth)
				textFormat: block.isShell ? TextEdit.MarkdownText : TextEdit.PlainText
				text: (block.isShell || block.isCompaction || block.isSessionMessage) ? "" : block.content
				markdownSource: block.isShell ? block.content : ""
				highlightImageTokens: !block.isShell && !block.isCompaction && !block.isSessionMessage
				font.family: block.isShell ? Theme.monoFamily : font.family
			}

			Item {
				id: sessionHeader
				visible: block.isSessionMessage
				enabled: block.isSessionMessage
				x: bubble.horizontalPadding + bubble.markerIndent
				y: bubble.verticalPadding
				width: bubble.contentWidth
				height: Math.max(senderIcon.height, prefixText.implicitHeight, senderTitle.implicitHeight, suffixText.implicitHeight, sessionCopy.visible ? sessionCopy.implicitHeight : 0, sessionChevron.implicitHeight)

				readonly property bool showsSessionTime: block.time > 0 && width >= 360
				readonly property real sessionRightWidth: sessionChevron.implicitWidth
					+ (sessionCopy.visible ? sessionCopy.implicitWidth + 8 : 0)
					+ (sessionTime.visible ? sessionTime.implicitWidth + 8 : 0)
				readonly property real maxHeaderRowWidth: Math.max(0, width - sessionRightWidth - 8)
				readonly property real maxSenderWidth: Math.max(
					0,
					maxHeaderRowWidth - senderPrefixArea.implicitWidth - senderSuffixArea.implicitWidth
				)
				Row {
					id: headerRow
					anchors { left: parent.left; top: parent.top; bottom: parent.bottom }
					width: Math.min(senderPrefixArea.implicitWidth + senderNameLink.width + senderSuffixArea.implicitWidth, sessionHeader.maxHeaderRowWidth)
					clip: true

					Item {
						id: senderPrefixArea
						objectName: "sessionMessagePrefix"
						implicitWidth: senderIcon.width + block.headerGap + prefixText.implicitWidth
						width: implicitWidth
						height: headerRow.height

						Row {
							anchors.verticalCenter: parent.verticalCenter
							spacing: block.headerGap

							Icon {
								id: senderIcon
								anchors.verticalCenter: parent.verticalCenter
								name: block.marker.icon
								size: 16
								color: block.marker.textColor
							}
							Text {
								id: prefixText
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: block.senderPrefix
								color: block.marker.textColor
								font.pixelSize: Theme.smallFontSize
								font.bold: true
							}
						}

						HoverHandler { cursorShape: Qt.PointingHandCursor }
						TapHandler { onTapped: block.toggleExpanded() }
					}

					Item {
						id: senderNameLink
						objectName: "sessionMessageSenderLink"
						property bool tipWanted: false
						width: Math.min(senderTitle.implicitWidth, sessionHeader.maxSenderWidth)
						height: headerRow.height
						Accessible.role: block.canJumpToSender ? Accessible.Button : Accessible.StaticText
						Accessible.name: block.sender !== "" ? block.sender : block.marker.title
						Accessible.description: block.canJumpToSender ? qsTr("Jump to source session") : ""

						Text {
							id: senderTitle
							textFormat: Text.PlainText
							anchors.verticalCenter: parent.verticalCenter
							width: parent.width
							elide: Text.ElideRight
							text: block.sender
							color: block.marker.textColor
							font.pixelSize: Theme.smallFontSize
							font.bold: true
							font.underline: block.canJumpToSender && senderLinkHover.hovered
						}
						HoverHandler {
							id: senderLinkHover
							cursorShape: Qt.PointingHandCursor
							onHoveredChanged: {
								if (hovered && block.canJumpToSender)
									senderNameLink.tipWanted = true
							}
						}
						TapHandler {
							onTapped: {
								if (block.canJumpToSender && block.chat && block.resolvedSenderId !== "") {
									const target = block.source === MessageSource.peer
										? ({ toolMatchKind: "peer_msg", toolMatchNeedle: block.peerMessageId })
										: ({ toolMatchKind: "spawn_child", toolMatchNeedle: block.chat.sessionId })
									block.chat.sessionRequested(block.resolvedSenderId, target)
								} else {
									block.toggleExpanded()
								}
							}
						}
						Loader {
							active: block.canJumpToSender && senderNameLink.tipWanted
							sourceComponent: PlainToolTip {
								parent: senderNameLink
								visible: block.canJumpToSender && senderLinkHover.hovered
								text: qsTr("Jump to source session")
							}
						}
					}

					Item {
						id: senderSuffixArea
						objectName: "sessionMessageSuffix"
						implicitWidth: suffixText.implicitWidth
						width: implicitWidth
						height: headerRow.height

						Text {
							id: suffixText
							textFormat: Text.PlainText
							anchors.verticalCenter: parent.verticalCenter
							text: block.senderSuffix
							color: block.marker.textColor
							font.pixelSize: Theme.smallFontSize
							font.bold: true
						}
						HoverHandler { cursorShape: Qt.PointingHandCursor }
						TapHandler { onTapped: block.toggleExpanded() }
					}
				}

				Item {
					id: sessionToggle
					objectName: "sessionMessageToggle"
					anchors {
						left: headerRow.right
						right: parent.right
						top: parent.top
						bottom: parent.bottom
					}

					Text {
						id: sessionTime
						textFormat: Text.PlainText
						visible: sessionHeader.showsSessionTime
						anchors { right: sessionCopy.visible ? sessionCopy.left : sessionChevron.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
						text: Format.clock(block.time)
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
						opacity: 0.75
					}
					MetaAction {
						id: sessionCopy
						visible: block.content !== ""
						z: 1
						anchors { right: sessionChevron.left; rightMargin: 8; verticalCenter: parent.verticalCenter }
						opacity: hovered ? 1 : 0.75
						iconName: sessionCopied.copied ? "check" : "copy"
						label: qsTr("Copy")
						onTriggered: {
							block.chat.copyRequested(block.messageId)
							sessionCopied.flash()
						}
						Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
					}
					Chevron {
						id: sessionChevron
						anchors { right: parent.right; verticalCenter: parent.verticalCenter }
						rotation: block.expanded ? 90 : 0
						Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
					}
					HoverHandler { cursorShape: Qt.PointingHandCursor }
					TapHandler { onTapped: block.toggleExpanded() }
					Accessible.role: Accessible.Button
					Accessible.name: block.marker.title
				}
			}

			Item {
				id: sessionBody

				property bool bodyLoaded: false
				property real openProgress: block.isSessionMessage && block.expanded && bodyLoaded ? 1 : 0
				readonly property real contentHeight: sessionBodyLoader.item && (sessionBodyLoader.item as Item).height > 0
					? (sessionBodyLoader.item as Item).height + block.headerGap
					: 0

				visible: block.isSessionMessage && (block.expanded || openProgress > 0)
				x: bubble.horizontalPadding + bubble.markerIndent
				y: bubble.verticalPadding + sessionHeader.height
				width: bubble.contentWidth
				height: openProgress === 1 ? contentHeight : Math.round(contentHeight * openProgress)
				clip: true

				Behavior on openProgress {
					enabled: block.ready
					NumberAnimation { id: sessionBodyAnim; duration: Motion.standard; easing.type: Motion.ease }
				}

				Loader {
					id: sessionBodyLoader
					y: block.headerGap
					width: parent.width
					active: block.isSessionMessage && (block.expanded || sessionBody.openProgress > 0)

					sourceComponent: RichContent {
						contentWidth: sessionBodyLoader.width
						segments: block.richBlocks
						onImageClicked: image => {
							if (block.chat)
								block.chat.imageClicked(image)
						}
					}
					onLoaded: {
						if (!block.ready) {
							sessionBody.bodyLoaded = true
							return
						}
						Qt.callLater(() => {
							if (!sessionBodyLoader || !sessionBodyLoader.item || !block || !block.expanded)
								return
							sessionBody.bodyLoaded = true
						})
					}
					onActiveChanged: if (!active) sessionBody.bodyLoaded = false
				}
			}
		}
	}
}
