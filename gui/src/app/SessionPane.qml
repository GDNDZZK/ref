// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import QtQuick.Controls
import RefGui

// One session: its conversation, status, jump-to-latest button and input box. Takes the
// session it shows; the window's single view and every split-view tile are one of these.
Item {
	id: pane

	required property ChatSession session
	// In a split-view tile: tighter margins.
	property bool compact: false
	property bool layoutCompact: compact
	property real layoutWidth: width
	readonly property real compactMargin: 10 // below the input box
	readonly property real compactColumnPadding: 16 // beside the conversation
	readonly property real questionMaxHeightRatio: 0.8 // of the pane, for the question card
	readonly property real sendButtonFallbackInset: 24 // Composer.padding(8) + SendButton.width(32) / 2
	readonly property real margin: compact ? compactMargin : Theme.composerBottomMargin
	readonly property real columnPadding: layoutCompact ? compactColumnPadding : Theme.pagePadding
	property bool keysEnabled: true
	// Whether the input box is there. A hidden one keeps its draft, attachments and queue;
	// the queue strip stays either way.
	property bool composerShown: true
	property bool readOnly: false
	property bool previewsAllowed: true
	readonly property bool pickerOpen: composerLoader.item ? Boolean(composerLoader.item.pickerOpen) : false
	readonly property bool lightboxOpen: lightboxLoader.active
	readonly property bool lightboxShowing: !!lightboxLoader.item && lightboxLoader.item.shown

	signal questionInteracted()

	function focusInput() {
		if (lightboxShowing) {
			lightboxLoader.item.forceActiveFocus()
			return
		}
		if (readOnly)
			return
		if (session && session.question.editing)
			return
		if (keysEnabled && session && session.answerKeysActive) {
			permissionKeys.forceActiveFocus()
			return
		}
		if (composerShown && composerLoader.item)
			(composerLoader.item as Composer).focusInput()
	}
	function itemIsInComposer(item) {
		for (let cur = item; cur; cur = cur.parent) {
			if (cur === composerLoader)
				return true
		}
		return false
	}
	function itemContainsScenePos(item, scenePos) {
		if (!item || !item.visible || item.opacity <= 0)
			return false
		if (item.width <= 0 || item.height <= 0)
			return false
		const p = item.mapFromItem(null, scenePos.x, scenePos.y)
		return p.x >= 0 && p.y >= 0 && p.x <= item.width && p.y <= item.height
	}
	function isInteractiveItem(item, scenePos, allowStatusLineBlank = false) {
		if (!item || !item.visible || item.opacity <= 0 || item === pane || item === touchEdges)
			return false
		const name = item.objectName ?? ""
		if (name === "composerLoader" || name === "readOnlyQueueLoader")
			return true
		if (name === "chatScrollBar")
			return item.scrollable !== false
		const typeName = item.toString()
		if ((typeName.startsWith("QQuickScrollBar") || typeName.startsWith("ThemedScrollBar") || typeName.startsWith("ScrollBar"))
				&& item.enabled !== false && (item.size === undefined || item.size < 1)) {
			return true
		}
		if (typeName.startsWith("ScrollHandle"))
			return true
		if (typeName.startsWith("Composer")
				|| (!allowStatusLineBlank && typeName.startsWith("StatusLine"))
				|| typeName.startsWith("QuestionCard")
				|| typeName.startsWith("StatusPill")
				|| typeName.startsWith("Lightbox")
				|| typeName.startsWith("CompletionPopup")
				|| typeName.startsWith("CircleButton")
				|| typeName.startsWith("TextButton")
				|| typeName.startsWith("IconButton")
				|| typeName.startsWith("CopyButton")
				|| typeName.startsWith("HoverCopyButton")
				|| typeName.startsWith("PermissionButton")
				|| typeName.startsWith("DialogButton")
				|| typeName.startsWith("OlderPill")
				|| typeName.startsWith("NewerPill")
				|| typeName.startsWith("SendButton")
				|| typeName.startsWith("MessagePositionButton")
				|| typeName.startsWith("TodoProgress")
				|| typeName.startsWith("MetaAction")
				|| typeName.startsWith("Thumbnail")) {
			return true
		}
		if (typeName.startsWith("QQuickMouseArea") && item.enabled !== false && item.acceptedButtons !== Qt.NoButton)
			return true
		if ((typeName.startsWith("QQuickTapHandler") || typeName.startsWith("QQuickDragHandler"))
				&& item.enabled !== false) {
			return true
		}
		if (item.Accessible && item.Accessible.role === Accessible.Button && item.enabled !== false)
			return true
		if (typeName.startsWith("ProseText") || typeName.startsWith("QQuickTextEdit")) {
			const local = item.mapFromItem(null, scenePos.x, scenePos.y)
			if (item.hoveredLink && item.hoveredLink !== "")
				return true
			if (typeof item.linkAt === "function" && item.linkAt(local.x, local.y) !== "")
				return true
			if (item.selectedText && item.selectedText.length > 0)
				return true
		}
		if (!typeName.startsWith("ChatView")) {
			const res = item.data
			if (res) {
				for (let i = 0; i < res.length; ++i) {
					const childObj = res[i]
					if (!childObj)
						continue
					const childType = childObj.toString()
					if ((childType.startsWith("QQuickTapHandler") || childType.startsWith("QQuickDragHandler"))
							&& childObj.enabled === true) {
						return true
					}
				}
			}
		}
		return false
	}
	function hasInteractiveItemHit(item, scenePos, allowStatusLineBlank = false) {
		if (!item || !item.visible || item.opacity <= 0)
			return false
		const inside = itemContainsScenePos(item, scenePos)
		if (item.clip && !inside)
			return false
		if (inside && isInteractiveItem(item, scenePos, allowStatusLineBlank))
			return true
		const children = item.children
		if (children) {
			for (let i = children.length - 1; i >= 0; --i) {
				if (hasInteractiveItemHit(children[i], scenePos, allowStatusLineBlank))
					return true
			}
		}
		return false
	}
	function hasInteractiveHitAt(scenePos, allowStatusLineBlank = false) {
		return hasInteractiveItemHit(pane, scenePos, allowStatusLineBlank)
	}

	function offerAnswerKey(event: var): bool {
		if (lightboxShowing)
			return true
		const handled = session.answerKey(event.key, event.text, event.modifiers, event.isAutoRepeat)
		if (!handled || !session.question.active || session.question.busy)
			return handled
		const arrow = event.key === Qt.Key_Up || event.key === Qt.Key_Down
		const letter = (event.key === Qt.Key_J || event.key === Qt.Key_K)
			&& !event.isAutoRepeat && !(event.modifiers & Qt.ShiftModifier)
		if (arrow || letter)
			questionCard.revealCurrent()
		return handled
	}

	// The keyboard goes to the answer keys while they may answer, and back to the input box after.
	function updateKeyFocus() {
		if (lightboxShowing || !session || session.question.editing)
			return
		if (keysEnabled && session.answerKeysActive)
			permissionKeys.forceActiveFocus()
		else if (permissionKeys.activeFocus) {
			if (keysEnabled && composerShown)
				focusInput()
			else
				permissionKeys.focus = false // release focus when keys are disabled or the input box is hidden so the host takes over
		}
	}

	// The keys start with a new guard time when this pane gets them: the user may just have clicked here,
	// or typed elsewhere, and must not answer by accident.
	function armKeys() {
		if (keysEnabled && session)
			session.restartAnswerGuard()
	}
	function openLightbox(image, list) {
		if (!image)
			return
		const items = (list && list.length > 0) ? list : [image]
		const focused = pane.Window.window ? pane.Window.window.activeFocusItem : null
		lightboxLoader.trigger = focused && focused.objectName === "previewAction" ? focused : null
		lightboxLoader.pendingSessionId = pane.session.sessionId
		lightboxLoader.pendingImage = image
		lightboxLoader.pendingImages = items
		if (lightboxLoader.item)
			(lightboxLoader.item as Lightbox).open(pane.session.sessionId, image, items)
		else
			lightboxLoader.active = true
	}

	onKeysEnabledChanged: {
		if (!keyGuardState.skipNextArmKeys)
			armKeys()
		updateKeyFocus()
	}
	function refreshPictures() {
		const box = lightboxLoader.item as Lightbox
		if (box && box.shown && !box.isExternalSource && pane.session)
			box.refreshPictures(pane.session.allImages())
	}

	Connections {
		target: pane.session ? pane.session.blocks : null
		ignoreUnknownSignals: true
		function onPreviewImagesChanged() { pane.refreshPictures() }
		function onRowsRemoved() { Qt.callLater(pane.refreshPictures) }
		function onRowsInserted() { Qt.callLater(pane.refreshPictures) }
		function onModelReset() { Qt.callLater(pane.refreshPictures) }
	}

	function invalidatePreviews() {
		++chat.previewEpoch
		const box = lightboxLoader.item as Lightbox
		if (box && box.image && box.image.preview)
			box.close()
	}

	onPreviewsAllowedChanged: {
		const box = lightboxLoader.item as Lightbox
		if (!previewsAllowed && box && box.image && box.image.preview)
			box.close()
	}

	Connections {
		target: pane.session
		function onReadyChanged() { pane.refreshPictures() }
		function onPreviewRetrying(id) {
			const box = lightboxLoader.item as Lightbox
			if (box)
				box.refreshPreview(id)
		}
	}

	Connections {
		target: Workspace
		function onClearImageCacheRequested() { pane.invalidatePreviews() }
		function onClearPreviewsRequested(sid) {
			if (!sid || (pane.session && sid === pane.session.sessionId))
				pane.invalidatePreviews()
		}
	}

	function syncChatSession() {
		if (!chat)
			return
		const next = pane.session
		const nextId = next ? next.sessionId : ""
		const nextBlocks = next ? next.blocks : null
		if (chat.session !== next)
			chat.session = next
		if (chat.sessionId !== nextId)
			chat.sessionId = nextId
		if (chat.activeBlocks !== nextBlocks)
			chat.activeBlocks = nextBlocks
	}
	Component.onCompleted: syncChatSession()
	onSessionChanged: {
		syncChatSession()
		if (lightboxLoader.item)
			(lightboxLoader.item as Lightbox).close()
		armKeys()
		updateKeyFocus()
	}
	Keys.onPressed: event => {
		if (pane.lightboxShowing) {
			event.accepted = true
			return
		}
		if (pane.readOnly || !pane.keysEnabled || !pane.session)
			return
		if (pane.offerAnswerKey(event)) {
			event.accepted = true
			return
		}
		const plainEsc = event.key === Qt.Key_Escape
			&& (event.modifiers & (Qt.ControlModifier | Qt.AltModifier | Qt.MetaModifier | Qt.ShiftModifier)) === 0
		if (!plainEsc)
			return
		if (pane.session.lastToolDelayed) {
			if (!event.isAutoRepeat) {
				pane.session.cancelDelayedTool()
				Workspace.showToast(ToastLevel.info, qsTr("Cancelled the delayed tool call"))
			}
			event.accepted = true
		} else if (!event.isAutoRepeat && pane.session.composer.escape()) {
			event.accepted = true
		}
	}

	// The rows are deleted inside the destructor of the ChatView, when its QML part is already gone, and the rows'
	// bindings that read the view then run against a half-destroyed object (TypeErrors). Dropping the rows first, while
	// the view is whole, ends them in the normal way.
	Component.onDestruction: chat.model = null
	clip: true

	ChatView {
		id: chat
		anchors { left: parent.left; right: parent.right; top: parent.top; bottom: dock.top }
		property var activeBlocks: null
		// Detach across prependPage reset so Qt 6 ListView with a header does not keep a phantom row-0 delegate.
		// session and sessionId are synced ahead of activeBlocks in syncChatSession() so rows never bounce through null.
		model: chat.prependingAnchor ? null : chat.activeBlocks
		compact: pane.compact
		previewsAllowed: pane.previewsAllowed
		readOnly: pane.readOnly
		layoutWidth: pane.layoutWidth
		sidePadding: pane.columnPadding
		agents: Workspace.config.agents
		knownSessions: Workspace.knownSessions
		permissionCount: pane.session.permissionCount
		moreBefore: pane.session.moreBefore
		hasNewer: pane.session.hasNewer
		loadingOlder: pane.session.loadingOlder
		loadingNewer: pane.session.loadingNewer
		olderError: pane.session.olderError
		newerError: pane.session.newerError
		onLoadOlderRequested: pane.session.loadOlder()
		onLoadNewerRequested: pane.session.loadNewer()
		onImageClicked: image => pane.openLightbox(image, pane.session.allImages())
		onGoalFileClicked: (messageId, callId, path) => Workspace.openDialog(DialogId.goalFile, {
			sessionId: pane.session.sessionId,
			messageId: messageId,
			callId: callId,
			path: path
		})
		onCancelRequested: pane.session.cancelDelayedTool()
		onRunNowRequested: callId => pane.session.runDelayedTool(callId)
		onUndoRequested: messageId => pane.session.undo(messageId)
		onCopyRequested: messageId => pane.session.copyMessage(messageId)
		onSessionRequested: (sessionId, target) => Workspace.openSession(sessionId, target ?? ({}))
		onSessionLookupRequested: query => Workspace.requestSessionResolution(query)
		onPermissionAnswered: (callId, allow, always) => {
			if (!pane.lightboxShowing)
				pane.session.permissionReply(callId, allow, always)
		}
	}

	QtObject {
		id: keyGuardState
		property bool skipNextArmKeys: false
	}

	// Takes the keyboard from the input box only while a question card is active (answerKeysActive),
	// and hands it back afterwards. Permission and delayed-tool shortcuts go through Composer.keyOffered
	// and Keys.onPressed instead so ordinary typing in the input box is unaffected.
	Item {
		id: permissionKeys
		objectName: "permissionKeys"

		Keys.onPressed: event => {
			pane.offerAnswerKey(event)
			event.accepted = true
		}

		Connections {
			target: pane.session

			function onAnswerChanged() {
				pane.updateKeyFocus()
			}
		}
	}

	// This session's last failure, until it is gone. Connection trouble, which concerns all
	// sessions, is the window's (Main).
	StatusPill {
		text: Workspace.connectionText === "" ? pane.session.statusText : ""
	}
	Text {
		textFormat: Text.PlainText
		anchors.centerIn: chat
		text: pane.readOnly ? qsTr("No messages yet") : qsTr("What are we building?")
		color: Theme.textMuted
		font.pixelSize: 22
		opacity: chat.count === 0 ? 1 : 0

		Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
	}


	// Carries an alert badge after an error arrived out of sight, until the button is
	// gone. The badge stays while the button fades out, so it does not pop away first.
	CircleButton {
		id: jumpToEnd

		readonly property bool shown: !chat.following || pane.session.hasNewer
		property bool alerting: false

		// Stacked above the send button, on its center line.
		x: (pane.readOnly ? readOnlyQueueLoader.x + readOnlyQueueLoader.width - pane.sendButtonFallbackInset : composerLoader.x + composerLoader.sendButtonCenterX) - width / 2
		anchors { bottom: dock.top; bottomMargin: 4 }
		opacity: shown ? 1 : 0
		visible: opacity > 0
		rimColor: alerting ? Theme.danger : Theme.accent
		rimCoreColor: alerting ? Theme.dangerText : Theme.accentText
		rimStrengthScale: alerting ? 0.56 : 0.36
		transform: Translate {
			y: jumpToEnd.shown ? 0 : 10
			Behavior on y { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
		}
		Accessible.name: qsTr("Jump to latest")

		onClicked: {
			if (pane.session.hasNewer)
				pane.session.jumpToLatest()
			else
				chat.glideToEnd()
		}
		onVisibleChanged: {
			if (visible)
				return
			alerting = false
			alert.opacity = 0 // the next alert enters again
		}

		Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

		Connections {
			target: chat
			// A later error while the badge is shown springs it again.
			function onErrorOutOfSight() {
				if (jumpToEnd.alerting) {
					alertFlourish.play()
					return
				}
				jumpToEnd.alerting = true
				alertFlourish.enter()
			}
		}

		Chevron {
			id: jumpArrow
			anchors.centerIn: parent
			width: 16
			height: 16
			rotation: 90 // points down
			color: jumpToEnd.hovered
				? (jumpToEnd.alerting ? Theme.dangerText : Theme.accentText)
				: Theme.textMuted
			strokeWidth: 2

			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

			transform: Translate {
				y: jumpToEnd.pressed ? 3.2 : (jumpToEnd.hovered ? 1.8 : 0)

				Behavior on y {
					SpringAnimation {
						spring: 5.0
						damping: 0.28
						epsilon: 0.02
					}
				}
			}
		}

		// Bottom touch-down bar that breathes in softly as the arrow sinks toward it.
		Rectangle {
			id: landingBar
			anchors.horizontalCenter: parent.horizontalCenter
			y: jumpToEnd.height * 0.5 + 6
			width: jumpToEnd.pressed ? 13 : (jumpToEnd.hovered ? 11 : 2)
			height: 2
			radius: height / 2
			color: jumpToEnd.alerting ? Theme.dangerText : Theme.accentText
			opacity: jumpToEnd.hovered || jumpToEnd.pressed ? 0.85 : 0

			Behavior on width {
				NumberAnimation {
					duration: 260
					easing.type: Easing.OutCubic
				}
			}
			Behavior on opacity {
				NumberAnimation {
					duration: 240
					easing.type: Easing.InOutCubic
				}
			}
			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

			transform: Translate {
				y: jumpToEnd.hovered || jumpToEnd.pressed ? 0 : 2.5

				Behavior on y {
					NumberAnimation {
						duration: 240
						easing.type: Easing.InOutCubic
					}
				}
			}
		}

		Flourish {
			id: alertFlourish
			target: alert
			color: Theme.danger
			ringReach: 2.5
		}

		// On the button's rim, at its upper right. The background-colored border
		// cuts it out of the button.
		AlertBadge {
			id: alert
			readonly property real rimOffset: jumpToEnd.width / 2 * Math.SQRT1_2 // from the button's center at 45°
			x: jumpToEnd.width / 2 + rimOffset - width / 2
			y: jumpToEnd.height / 2 - rimOffset - height / 2
			implicitWidth: 16
			implicitHeight: 16
			border.color: Theme.background
			border.width: 2
			opacity: 0 // the Flourish fades it in
			visible: jumpToEnd.alerting
		}
	}

	// Called after layout by the active editor or the current question page.
	function revealInDock(item: Item): void {
		if (!dock.scrollable || !item || !item.visible)
			return
		const top = item.mapToItem(dock.contentItem, 0, 0).y
		const y = Math.min(top, Math.max(dock.contentY, top + item.height - dock.height))
		if (y !== dock.contentY) {
			dockScroller.stop()
			dock.cancelFlick()
			dock.contentY = Math.max(0, Math.min(y, dockScroller.maxContentY))
		}
	}

	// Scroll the stack only when even one line and the question controls do not fit.
	Flickable {
		id: dock
		objectName: "sessionDock"
		readonly property real composerBudget: Math.max(0, pane.height - statusLine.height - pane.margin - questionCard.minimumHeight)
		readonly property real loaderHeight: pane.readOnly ? readOnlyQueueLoader.height : composerLoader.height
		readonly property real bottomGap: Math.min(pane.margin, loaderHeight)
		readonly property bool scrollable: contentHeight > height

		anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
		contentWidth: width
		contentHeight: questionCard.height + statusLine.height + loaderHeight + bottomGap
		height: Math.min(pane.height, contentHeight)
		interactive: scrollable
		acceptedButtons: Qt.NoButton
		boundsBehavior: Flickable.StopAtBounds
		// The pane clips overflow. Leave the completion popup free to extend above the dock.
		ScrollBar.vertical: ThemedScrollBar {
			objectName: "dockScrollBar"
			scrollActive: dockScroller.active
		}
		SmoothScroller {
			id: dockScroller
			parent: dock
			target: dock
			enabled: dock.scrollable
		}
		function clampOffset(): void {
			const bound = Math.max(0, contentHeight - height)
			if (!scrollable || contentY < 0 || contentY > bound) {
				cancelFlick()
				contentY = Math.max(0, Math.min(contentY, bound))
			}
		}
		onHeightChanged: clampOffset()
		onContentHeightChanged: clampOffset()

		QuestionCard {
			id: questionCard
			enabled: !pane.lightboxShowing
			anchors { horizontalCenter: parent.horizontalCenter; bottom: statusLine.top }
			width: chat.columnWidth
			prompt: pane.session.question
			readOnly: pane.readOnly
			dockScrollable: dock.scrollable
			maxHeight: Math.max(minimumHeight, Math.min(pane.height * pane.questionMaxHeightRatio,
				pane.height - statusLine.height - dock.loaderHeight - dock.bottomGap))
			onRevealRequested: viewport => pane.revealInDock(viewport)
			onInteracted: {
				if (!pane.keysEnabled) {
					keyGuardState.skipNextArmKeys = true
					try {
						pane.questionInteracted()
					} finally {
						keyGuardState.skipNextArmKeys = false
					}
				}
				pane.updateKeyFocus()
			}
		}

		StatusLine {
			id: statusLine
			session: pane.session
			readOnly: pane.readOnly
			currentSeq: chat.bottomVisibleSeq
			anchors { horizontalCenter: parent.horizontalCenter; bottom: pane.readOnly ? readOnlyQueueLoader.top : composerLoader.top }
			width: chat.columnWidth
			onTodoDismissed: pane.focusInput()
			onPositionDismissed: pane.focusInput()
			onJumpRequested: seq => {
				if (seq >= pane.session.totalMessages) {
					if (pane.session.hasNewer)
						pane.session.jumpToLatest()
					else
						chat.glideToEnd()
				} else {
					pane.session.jumpToMessage(seq)
				}
			}
		}
		Loader {
			id: composerLoader
			objectName: "composerLoader"
			anchors { horizontalCenter: parent.horizontalCenter; bottom: parent.bottom; bottomMargin: dock.bottomGap }
			width: chat.columnWidth
			active: !pane.readOnly
			readonly property real sendButtonCenterX: item ? (item as Composer).sendButtonCenterX : width - pane.sendButtonFallbackInset
			sourceComponent: Composer {
				enabled: !pane.lightboxShowing
				width: composerLoader.width
				session: pane.session
				boxShown: pane.composerShown
				heightBudget: dock.composerBudget
				dockScrollable: dock.scrollable
				onInputActivity: viewport => pane.revealInDock(viewport)
				onSubmitted: {
					if (pane.session.hasNewer)
						pane.session.jumpToLatest()
					else
						chat.following = true
				}
				// With a request pending, its keys come before the input box, wherever the caret is.
				onKeyOffered: event => event.accepted = pane.keysEnabled && pane.offerAnswerKey(event)
				onAttachmentClicked: (image, list) => pane.openLightbox(image, list)
			}
		}
		Loader {
			id: readOnlyQueueLoader
			objectName: "readOnlyQueueLoader"
			anchors { horizontalCenter: parent.horizontalCenter; bottom: parent.bottom; bottomMargin: dock.bottomGap }
			width: chat.columnWidth
			active: pane.readOnly
			sourceComponent: QueueStrip {
				width: readOnlyQueueLoader.width
				model: pane.session.composer.queue
				dockScrollable: dock.scrollable
				readOnly: true
				knownSessions: Workspace.knownSessions
			}
		}
	}

	// StopAtBounds gives an outward touch drag to the next Flickable. Only stop it at
	// the last local edge, before it starts moving the tile grid.
	// Once caught, the touch must lift before a reverse drag can scroll natively.
	Item {
		id: touchEdges
		anchors.fill: dock
		DragHandler {
			id: edgeDrag
			target: null
			enabled: !pane.lightboxShowing
			acceptedDevices: PointerDevice.TouchScreen
			grabPermissions: PointerHandler.CanTakeOverFromItems
			xAxis.enabled: false
			yAxis.enabled: edgeDrag.active || (edgeDrag.atTop && edgeDrag.deltaY > 0) || (edgeDrag.atBottom && edgeDrag.deltaY < 0)
			readonly property real deltaY: centroid.scenePosition.y - centroid.scenePressPosition.y
			property bool atTop: false
			property bool atBottom: false

			function hitsBar(view: Flickable, pos: point): bool {
				const bar = view.ScrollBar.vertical
				return bar.enabled && bar.interactive && bar.size < 1 && pane.itemContainsScenePos(bar, pos)
			}

			function innerView(pos: point): Flickable {
				if (pane.itemContainsScenePos(questionCard.viewport, pos))
					return questionCard.viewport
				const composer = composerLoader.item as Composer
				if (composer && pane.itemContainsScenePos(composer.inputViewport, pos))
					return composer.inputViewport
				const strip = readOnlyQueueLoader.item as QueueStrip
				const queue = composer ? composer.queueViewport : strip?.viewport
				return pane.itemContainsScenePos(queue, pos) ? queue : null
			}

			onGrabChanged: (transition, eventPoint) => {
				if (transition !== PointerDevice.GrabPassive)
					return
				const pos = eventPoint.scenePosition
				// Dragging a handle inward moves the finger in the outward content direction.
				if (hitsBar(dock, pos) || hitsBar(questionCard.viewport, pos)) {
					atTop = false
					atBottom = false
					return
				}
				const view = innerView(pos)
				const innerScrolls = !!view && view.interactive && !(view.atYBeginning && view.atYEnd)
				const local = dock.scrollable || innerScrolls
				atTop = local && (!innerScrolls || view.atYBeginning) && (!dock.scrollable || dock.atYBeginning)
				atBottom = local && (!innerScrolls || view.atYEnd) && (!dock.scrollable || dock.atYEnd)
			}
		}
	}

	Loader {
		id: lightboxLoader
		z: 100
		anchors.fill: parent
		active: false
		property string pendingSessionId: ""
		property var pendingImage: null
		property var pendingImages: []
		property Item trigger: null

		sourceComponent: Lightbox {
			previewSession: pane.session
			previewsAllowed: pane.previewsAllowed && !pane.readOnly
		}
		onLoaded: {
			if (pendingImage)
				(item as Lightbox).open(pendingSessionId, pendingImage, pendingImages)
		}
		Connections {
			target: lightboxLoader.item
			function onClosed() {
				const trigger = lightboxLoader.trigger
				const answering = pane.keysEnabled && pane.session && pane.session.answerKeysActive
				if (pane.keysEnabled && pane.session && pane.session.question.editing)
					questionCard.focusEditingAnswer()
				else if (answering)
					permissionKeys.forceActiveFocus()
				else if (trigger && trigger.visible && trigger.enabled && trigger.Window.window)
					trigger.forceActiveFocus(Qt.TabFocusReason)
				else
					pane.focusInput()
				lightboxLoader.trigger = null
				lightboxLoader.pendingImages = []
				lightboxLoader.pendingImage = null
				if (lightboxLoader.item && !lightboxLoader.item.visible && !lightboxLoader.item.shown)
					lightboxLoader.active = false
			}
			function onVisibleChanged() {
				if (lightboxLoader.item && !lightboxLoader.item.visible && !lightboxLoader.item.shown) {
					lightboxLoader.pendingImage = null
					lightboxLoader.active = false
				}
			}
		}
	}

	Component.onCompleted: {
		armKeys()
		if (composerShown)
			focusInput()
	}
}
