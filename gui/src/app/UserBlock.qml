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
	required property string goalContextText
	required property int goalImageCount
	required property var goalEntries
	required property var instructionPaths
	required property var instructionEntries

	readonly property bool isCompaction: source === MessageSource.compaction
	readonly property bool isShell: source === MessageSource.shell
	readonly property bool isInstructions: source === MessageSource.instructions
	readonly property bool isSessionMessage: source === MessageSource.peer || source === MessageSource.spawn
	readonly property bool hasGoalContext: goalContextText !== "" || goalImageCount > 0
	readonly property string goalSummaryLabel: goalImageCount <= 0
		? qsTr("Goal injected")
		: (goalImageCount === 1
			? qsTr("Goal injected · 1 image")
			: qsTr("Goal injected · %1 images").arg(goalImageCount))
	readonly property string goalImagesLabel: goalImageCount <= 0
		? ""
		: (goalImageCount === 1
			? qsTr("1 image")
			: qsTr("%1 images").arg(goalImageCount))
	readonly property var effectiveInstructionPaths: {
		const paths = block.instructionPaths ?? []
		if (paths.length > 0)
			return paths
		return Fields.toArray(block.instructionEntries).map(entry => entry.path ?? "").filter(p => p !== "")
	}
	readonly property string instructionsSummary: {
		const paths = block.effectiveInstructionPaths
		if (paths.length === 0)
			return ""
		const first = block.shortPath(paths[0])
		return paths.length === 1 ? first : (first + " +" + (paths.length - 1))
	}
	readonly property string instructionsTooltip: block.effectiveInstructionPaths.join("\n")
	property bool goalExpanded: false
	readonly property string resolvedSenderId: isSessionMessage && block.chat ? block.chat.resolveSessionId(block.senderId) : ""
	readonly property string senderDisplay: isSessionMessage && block.chat
		? block.chat.resolveSessionLabel(block.senderId, block.sender)
		: block.sender
	readonly property bool hasSessionLink: isSessionMessage && resolvedSenderId !== ""
	readonly property bool canJumpToSender: hasSessionLink && senderDisplay !== ""
	readonly property bool hasMarker: source !== MessageSource.human && !isCompaction && !isInstructions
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
	defaultBottomGap: (isCompaction || isInstructions || (isSessionMessage && followedByReasoning)) ? Theme.sessionMessageAfterGap : Theme.blockSpacing
	function shortPath(path) {
		if (typeof path !== "string" || path === "")
			return ""
		const normalized = path.replace(/\\/g, "/").replace(/\/+$/, "")
		const parts = normalized.split("/").filter(p => p.length > 0)
		if (parts.length === 0)
			return path
		if (parts.length <= 2)
			return parts.join("/")
		return parts[parts.length - 2] + "/" + parts[parts.length - 1]
	}
	function omittedLabel(code) {
		if (code === "too_large")
			return qsTr("too large")
		if (code === "budget_exceeded")
			return qsTr("budget exceeded")
		if (code === "unreadable")
			return qsTr("unreadable")
		return qsTr("omitted")
	}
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

	Component {
		id: goalEntriesComponent

		Column {
			id: goalEntriesColumn
			width: parent ? parent.width : 0
			spacing: 10

			Repeater {
				model: block.goalEntries ?? []

				delegate: Column {
					id: goalEntry
					objectName: "goalEntry"
					required property var modelData
					required property int index
					readonly property string body: modelData.body ?? ""
					readonly property bool hasHeader: !(modelData.isText === true) && (modelData.path ?? "") !== ""
					readonly property bool foldable: hasHeader && body !== ""
					property bool expanded: false
					readonly property bool bodyShown: foldable ? expanded : body !== ""
					width: goalEntriesColumn.width
					spacing: 6

					Rectangle {
						visible: goalEntry.index > 0
						width: goalEntry.width
						height: 1
						color: Theme.border
					}

					Rectangle {
						id: goalEntryHeader
						objectName: "goalEntryHeader"
						readonly property int inset: 6 // hover fill reaches past the text; < the 10px card padding
						readonly property string omittedCode: goalEntry.modelData.omitted ?? ""
						readonly property real byteCount: Number(goalEntry.modelData.bytes ?? 0)
						readonly property bool hasOmittedSize: omittedCode !== "" && isFinite(byteCount) && byteCount > 0
						visible: goalEntry.hasHeader
						x: -inset
						width: goalEntry.width + 2 * inset
						height: goalEntryRow.implicitHeight + 8
						radius: Theme.radiusSmall
						color: goalEntryHover.hovered ? Theme.surfaceHover : "transparent"
						Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

						Row {
							id: goalEntryRow
							x: goalEntryHeader.inset
							anchors.verticalCenter: parent.verticalCenter
							width: Math.max(0, goalEntry.width - (goalEntryChevron.visible ? goalEntryChevron.implicitWidth + spacing : 0))
							spacing: 6

							Icon {
								id: goalEntryIcon
								anchors.verticalCenter: parent.verticalCenter
								name: "file-text"
								size: 16
								color: Theme.textMuted
							}
							Text {
								id: goalEntryPath
								objectName: "goalEntryPath"
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								width: Math.min(implicitWidth, Math.max(0, goalEntryRow.width - goalEntryIcon.width - goalEntryRow.spacing - (goalOmittedBadge.visible ? goalOmittedBadge.width + goalEntryRow.spacing : 0) - (goalOmittedBytes.visible ? goalOmittedBytes.width + goalEntryRow.spacing : 0)))
								text: goalEntry.modelData.path ?? ""
								color: Theme.text
								font.family: Theme.monoFamily
								font.pixelSize: Theme.smallFontSize
								elide: Text.ElideMiddle
							}
							Rectangle {
								id: goalOmittedBadge
								objectName: "goalEntryOmittedBadge"
								visible: goalEntryHeader.omittedCode !== ""
								anchors.verticalCenter: parent.verticalCenter
								width: goalOmittedLabel.implicitWidth + 10
								height: 18
								radius: Theme.radiusSmall
								color: Theme.warningSurface
								border.color: Theme.warningBorder

								Text {
									id: goalOmittedLabel
									textFormat: Text.PlainText
									anchors.centerIn: parent
									text: block.omittedLabel(goalEntryHeader.omittedCode)
									color: Theme.warningText
									font.pixelSize: Theme.microFontSize
								}
							}
							Text {
								id: goalOmittedBytes
								objectName: "goalEntryOmittedBytes"
								visible: goalEntryHeader.hasOmittedSize
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								text: goalEntryHeader.hasOmittedSize ? Format.bytes(goalEntryHeader.byteCount) : ""
								color: Theme.textMuted
								font.pixelSize: Theme.smallFontSize
							}
						}
						Chevron {
							id: goalEntryChevron
							visible: goalEntry.foldable
							anchors { right: parent.right; rightMargin: goalEntryHeader.inset; verticalCenter: parent.verticalCenter }
							rotation: goalEntry.expanded ? 90 : 0
							Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
						}

						HoverHandler { id: goalEntryHover; enabled: goalEntry.foldable; cursorShape: Qt.PointingHandCursor }
						TapHandler { enabled: goalEntry.foldable; onTapped: goalEntry.expanded = !goalEntry.expanded }
						Accessible.role: goalEntry.foldable ? Accessible.Button : Accessible.StaticText
						Accessible.name: goalEntry.modelData.path ?? ""
						Accessible.onPressAction: if (goalEntry.foldable) goalEntry.expanded = !goalEntry.expanded
					}

					Loader {
						width: goalEntry.width
						visible: goalEntry.bodyShown
						active: goalEntry.bodyShown
						sourceComponent: RichContent {
							objectName: "goalContextText"
							contentWidth: goalEntry.width
							segments: ToolInfo.parseRichContent(goalEntry.body)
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

			Row {
				id: goalImagesHint
				objectName: "goalContextImagesHint"
				visible: block.goalImageCount > 0
				width: goalEntriesColumn.width
				spacing: 6

				Icon {
					anchors.verticalCenter: parent.verticalCenter
					name: "image"
					size: 16
					color: Theme.textMuted
				}
				Text {
					textFormat: Text.PlainText
					anchors.verticalCenter: parent.verticalCenter
					text: block.goalImageCount === 1
						? qsTr("1 image attached")
						: qsTr("%1 images attached").arg(block.goalImageCount)
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
				}
			}
		}
	}

	Component {
		id: embeddedGoalComponent

		Rectangle {
			id: embeddedGoalSection
			objectName: "embeddedGoalSection"
			width: parent ? parent.width : 0
			implicitHeight: embeddedGoalColumn.implicitHeight + 16
			height: implicitHeight
			radius: Theme.radiusSmall
			color: Theme.surface
			border.color: Theme.border

			Column {
				id: embeddedGoalColumn
				x: 10
				y: 8
				width: Math.max(0, embeddedGoalSection.width - 20)
				spacing: 8

				Row {
					id: embeddedGoalHeader
					spacing: 6
					width: embeddedGoalColumn.width

					Icon {
						anchors.verticalCenter: parent.verticalCenter
						name: "todo"
						size: 16
						color: Theme.textMuted
					}
					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: qsTr("Goal")
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
						font.bold: true
					}
					Text {
						visible: block.goalImageCount > 0
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: "\u00b7 " + block.goalImagesLabel
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
					}
				}

				Loader {
					width: embeddedGoalColumn.width
					active: true
					sourceComponent: goalEntriesComponent
				}
			}
		}
	}

	// Who the message is from, as its header says it, by source.
	readonly property var markers: ({
		[MessageSource.peer]: { title: qsTr("message from \"%1\"").arg(senderDisplay), icon: "chat-send", color: Theme.info, textColor: Theme.infoText },
		[MessageSource.spawn]: { title: qsTr("created by \"%1\"").arg(senderDisplay), icon: "chat-plus", color: Theme.info, textColor: Theme.infoText },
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
					Item {
						id: compactionGoalIcon
						objectName: "compactionGoalIcon"
						property bool tipWanted: false
						visible: block.hasGoalContext
						anchors.verticalCenter: parent.verticalCenter
						width: 16
						height: 16

						Icon {
							anchors.centerIn: parent
							name: "todo"
							size: 16
							color: Theme.textMuted
						}
						HoverHandler {
							id: compactionGoalHover
							onHoveredChanged: {
								if (hovered)
									compactionGoalIcon.tipWanted = true
							}
						}
						Loader {
							active: block.hasGoalContext && compactionGoalIcon.tipWanted
							sourceComponent: PlainToolTip {
								parent: compactionGoalIcon
								visible: block.hasGoalContext && compactionGoalHover.hovered
								text: block.goalSummaryLabel
							}
						}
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

				sourceComponent: Column {
					id: summaryBodyColumn
					width: summaryLoader.width
					spacing: 10

					Loader {
						width: summaryBodyColumn.width
						visible: block.hasGoalContext
						active: block.hasGoalContext
						sourceComponent: embeddedGoalComponent
					}

					Item {
						width: summaryBodyColumn.width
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
		}

		Rectangle {
			id: bubble

			readonly property int horizontalPadding: 14
			readonly property int verticalPadding: 9
			readonly property real markerIndent: block.hasMarker ? block.markerBarWidth + block.markerGap : 0
			readonly property real contentWidth: Math.max(0, block.columnWidth - 2 * horizontalPadding - markerIndent)
			readonly property real textWidth: Math.max(message.width, markerRow.visible ? markerRow.width : 0)

			visible: !block.isCompaction && !block.isInstructions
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
				visible: !block.isCompaction && !block.isInstructions && !block.isSessionMessage
				x: bubble.horizontalPadding + bubble.markerIndent
				y: bubble.verticalPadding + (markerRow.visible ? markerRow.height + block.headerGap : 0)
				width: Math.min(implicitWidth, bubble.contentWidth)
				textFormat: block.isShell ? TextEdit.MarkdownText : TextEdit.PlainText
				text: (block.isShell || block.isCompaction || block.isInstructions || block.isSessionMessage) ? "" : block.content
				markdownSource: block.isShell ? block.content : ""
				highlightImageTokens: !block.isShell && !block.isCompaction && !block.isInstructions && !block.isSessionMessage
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
					+ (sessionGoalIcon.visible ? sessionGoalIcon.width + 8 : 0)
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
						Accessible.name: block.senderDisplay !== "" ? block.senderDisplay : block.marker.title
						Accessible.description: block.canJumpToSender ? qsTr("Jump to source session") : ""

						Text {
							id: senderTitle
							textFormat: Text.PlainText
							anchors.verticalCenter: parent.verticalCenter
							width: parent.width
							elide: Text.ElideRight
							text: block.senderDisplay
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

					Item {
						id: sessionGoalIcon
						objectName: "sessionHeaderGoalIcon"
						property bool tipWanted: false
						visible: block.hasGoalContext
						anchors {
							right: sessionTime.visible ? sessionTime.left : (sessionCopy.visible ? sessionCopy.left : sessionChevron.left)
							rightMargin: 8
							verticalCenter: parent.verticalCenter
						}
						width: 16
						height: 16
						opacity: 0.75

						Icon {
							anchors.centerIn: parent
							name: "todo"
							size: 16
							color: Theme.textMuted
						}
						HoverHandler {
							id: sessionGoalHover
							onHoveredChanged: {
								if (hovered)
									sessionGoalIcon.tipWanted = true
							}
						}
						Loader {
							active: block.hasGoalContext && sessionGoalIcon.tipWanted
							sourceComponent: PlainToolTip {
								parent: sessionGoalIcon
								visible: block.hasGoalContext && sessionGoalHover.hovered
								text: block.goalSummaryLabel
							}
						}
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

					sourceComponent: Column {
						id: sessionBodyColumn
						width: sessionBodyLoader.width
						spacing: 8

						Loader {
							width: sessionBodyColumn.width
							visible: block.hasGoalContext
							active: block.hasGoalContext
							sourceComponent: embeddedGoalComponent
						}

						RichContent {
							contentWidth: sessionBodyColumn.width
							segments: block.richBlocks
							onImageClicked: image => {
								if (block.chat)
									block.chat.imageClicked(image)
							}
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

		Column {
			id: instructionsIndicator
			objectName: "instructionsIndicator"
			visible: block.isInstructions
			width: parent.width
			spacing: 4

			Rectangle {
				id: instructionsChip
				objectName: "instructionsToggle"
				width: Math.min(instructionsIndicator.width, instructionsRow.implicitWidth + 20)
				height: 24
				radius: height / 2
				color: instructionsHover.hovered ? Theme.surfaceHover : Theme.surface
				border.color: Theme.border

				Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				Row {
					id: instructionsRow
					anchors.centerIn: parent
					spacing: 6
					readonly property real staticWidth: instructionsIcon.width
						+ instructionsLabel.implicitWidth
						+ (instructionsDot.visible ? instructionsDot.implicitWidth : 0)
						+ instructionsChevron.implicitWidth
						+ (instructionsDot.visible ? 4 : 2) * spacing

					Icon {
						id: instructionsIcon
						anchors.verticalCenter: parent.verticalCenter
						name: "file-text"
						size: 16
						color: Theme.textMuted
					}
					Text {
						id: instructionsLabel
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: qsTr("Loaded instructions")
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
					}
					Text {
						id: instructionsDot
						visible: block.instructionsSummary !== ""
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: "\u00b7"
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
					}
					Text {
						id: instructionsSummaryText
						objectName: "instructionsSummaryText"
						visible: block.instructionsSummary !== ""
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						width: Math.min(implicitWidth, Math.max(0, instructionsIndicator.width - 20 - instructionsRow.staticWidth))
						text: block.instructionsSummary
						color: Theme.textMuted
						font.family: Theme.monoFamily
						font.pixelSize: Theme.smallFontSize
						elide: Text.ElideMiddle
					}
					Chevron {
						id: instructionsChevron
						anchors.verticalCenter: parent.verticalCenter
						rotation: block.expanded ? 90 : 0
						Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
					}
				}

				HoverHandler { id: instructionsHover; cursorShape: Qt.PointingHandCursor }
				TapHandler { onTapped: block.toggleExpanded() }
				PlainToolTip {
					visible: instructionsHover.hovered && block.instructionsTooltip !== ""
					text: block.instructionsTooltip
				}
				Accessible.role: Accessible.Button
				Accessible.name: block.instructionsSummary !== ""
					? (qsTr("Loaded instructions") + " \u00b7 " + block.instructionsSummary)
					: qsTr("Loaded instructions")
			}

			Rectangle {
				id: instructionsPanel
				objectName: "instructionsPanel"
				visible: block.isInstructions && block.expanded
				width: parent.width
				implicitHeight: instructionsLoader.item ? (instructionsLoader.item as Item).implicitHeight + 20 : 0
				radius: Theme.radiusSmall
				color: Theme.surface
				border.color: Theme.border

				Loader {
					id: instructionsLoader
					x: 12
					y: 10
					width: Math.max(0, parent.width - 24)
					active: block.isInstructions && block.expanded

					sourceComponent: Column {
						id: instructionsEntriesColumn
						width: instructionsLoader.width
						spacing: 10

						Repeater {
							model: block.instructionEntries ?? []

							delegate: Column {
								id: instrEntry
								required property var modelData
								required property int index
								width: instructionsEntriesColumn.width
								spacing: 6

								Rectangle {
									visible: instrEntry.index > 0
									width: instrEntry.width
									height: 1
									color: Theme.border
								}

								Row {
									id: instrEntryHeader
									readonly property string omittedCode: instrEntry.modelData.omitted ?? ""
									readonly property real byteCount: Number(instrEntry.modelData.bytes ?? 0)
									readonly property bool hasOmittedSize: omittedCode !== "" && isFinite(byteCount) && byteCount > 0
									visible: (instrEntry.modelData.path ?? "") !== ""
									width: instrEntry.width
									spacing: 6

									Icon {
										id: instrEntryIcon
										anchors.verticalCenter: parent.verticalCenter
										name: "file-text"
										size: 16
										color: Theme.textMuted
									}
									Text {
										id: instrEntryPath
										objectName: "instructionEntryPath"
										textFormat: Text.PlainText
										anchors.verticalCenter: parent.verticalCenter
										width: Math.min(implicitWidth, Math.max(0, instrEntryHeader.width - instrEntryIcon.width - instrEntryHeader.spacing - (instrOmittedBadge.visible ? instrOmittedBadge.width + instrEntryHeader.spacing : 0) - (instrOmittedBytes.visible ? instrOmittedBytes.width + instrEntryHeader.spacing : 0)))
										text: instrEntry.modelData.path ?? ""
										color: Theme.text
										font.family: Theme.monoFamily
										font.pixelSize: Theme.smallFontSize
										elide: Text.ElideMiddle
									}
									Rectangle {
										id: instrOmittedBadge
										objectName: "instructionEntryOmittedBadge"
										visible: instrEntryHeader.omittedCode !== ""
										anchors.verticalCenter: parent.verticalCenter
										width: instrOmittedLabel.implicitWidth + 10
										height: 18
										radius: Theme.radiusSmall
										color: Theme.warningSurface
										border.color: Theme.warningBorder

										Text {
											id: instrOmittedLabel
											textFormat: Text.PlainText
											anchors.centerIn: parent
											text: block.omittedLabel(instrEntryHeader.omittedCode)
											color: Theme.warningText
											font.pixelSize: Theme.microFontSize
										}
									}
									Text {
										id: instrOmittedBytes
										objectName: "instructionEntryOmittedBytes"
										visible: instrEntryHeader.hasOmittedSize
										textFormat: Text.PlainText
										anchors.verticalCenter: parent.verticalCenter
										text: instrEntryHeader.hasOmittedSize ? Format.bytes(instrEntryHeader.byteCount) : ""
										color: Theme.textMuted
										font.pixelSize: Theme.smallFontSize
									}
								}

								RichContent {
									objectName: "instructionEntryText"
									readonly property string body: instrEntry.modelData.body ?? ""
									visible: body !== ""
									contentWidth: instrEntry.width
									segments: visible ? ToolInfo.parseRichContent(body) : []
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
				}
			}
		}

		Column {
			id: goalIndicator
			objectName: "goalContextIndicator"
			visible: block.hasGoalContext && !block.isSessionMessage && !block.isCompaction
			width: parent.width
			spacing: 4

			Rectangle {
				id: goalChip
				objectName: "goalContextToggle"
				width: goalRow.implicitWidth + 20
				height: 24
				radius: height / 2
				color: goalHover.hovered ? Theme.surfaceHover : Theme.surface
				border.color: Theme.border

				Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				Row {
					id: goalRow
					anchors.centerIn: parent
					spacing: 6

					Icon {
						anchors.verticalCenter: parent.verticalCenter
						name: "todo"
						size: 16
						color: Theme.textMuted
					}
					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						text: block.goalSummaryLabel
						color: Theme.textMuted
						font.pixelSize: Theme.smallFontSize
					}
					Chevron {
						anchors.verticalCenter: parent.verticalCenter
						rotation: block.goalExpanded ? 90 : 0
						Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
					}
				}

				HoverHandler { id: goalHover; cursorShape: Qt.PointingHandCursor }
				TapHandler { onTapped: block.goalExpanded = !block.goalExpanded }
				Accessible.role: Accessible.Button
				Accessible.name: block.goalSummaryLabel
			}

			Rectangle {
				id: goalPanel
				objectName: "goalContextPanel"
				visible: goalIndicator.visible && block.goalExpanded
				width: parent.width
				implicitHeight: goalLoader.item ? (goalLoader.item as Item).implicitHeight + 16 : 0
				radius: Theme.radiusSmall
				color: Theme.surface
				border.color: Theme.border

				Loader {
					id: goalLoader
					x: 10
					y: 8
					width: Math.max(0, parent.width - 20)
					active: goalIndicator.visible && block.goalExpanded
					sourceComponent: goalEntriesComponent
				}
			}
		}
	}
}
