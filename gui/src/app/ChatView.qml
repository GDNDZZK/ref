// Adapted from an early version of LightBlueCube/qutie
pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls.Basic
import QtQml.Models
import RefGui

// The conversation, one delegate per block, centered in a reading column.
//
// Following: while `following`, contentY chases the end with an exponential ease
// instead of jumping. Only user gestures change `following`: scrolling (wheel,
// touchpad, touch) or dragging the scroll bar releases it, and ending such a gesture
// at the end re-engages it (when at the live tail, `!hasNewer`).
//
// Wheel: each notch adds to the relative `wheelRemaining` distance (with `wheelTarget`
// derived from `contentY + wheelRemaining`), so fast notches add up and survive
// contentY shifts while gliding. Flickable's own wheel animation restarts from wherever
// the previous notch got to and drops the rest of its distance. Touchpad deltas are
// already continuous and move the content directly.
//
// Both chases (following, wheel) step in whole pixels; see scrollStep().
//
// Sliding window: the model holds a contiguous slice [loadedStart, loadedEnd) out of
// `totalMessages`. Older and newer pages load on demand at the top/bottom pills or via
// the scrubber / status-line jump popup.
ListView {
	id: view

	property real sidePadding: Theme.pagePadding // narrower in a split-view tile
	property real layoutWidth: width
	readonly property real columnWidth: Math.max(0, Math.min(layoutWidth - 2 * sidePadding, Theme.contentWidth))
	property bool following: true
	property real previousHeight: 0
	property string sessionId // the session whose pictures the rows show
	property var session: null
	property bool trimmingWindow: false
	property int trimmingGen: 0
	property int anchorSeq: -1
	property int anchorRowOffset: 0
	property real anchorOffset: 0
	property bool moreBefore: false // the backend has earlier messages
	property bool hasNewer: false // the backend has newer messages beyond the loaded window
	property bool loadingOlder: false
	property bool loadingNewer: false
	property string olderError
	property string newerError
	property int bottomVisibleSeq: 0 // 1-based message number at bottom of viewport, 0 when empty
	property real bottomIntraRatio: 0 // 0..1 fraction of bottomVisibleSeq traversed by viewport bottom
	property real visibleMsgCount: 0 // fractional messages intersecting the viewport
	property bool pendingJumpToEnd: false
	property int pendingJumpSeq: -2 // -2 = none, -1 = end, >= 0 = target seq
	readonly property bool prepending: loadingOlder // rows added now are earlier history
	readonly property bool appendingPage: loadingNewer // rows added now are newer history page
	property int permissionCount: 0 // tool calls waiting for the user's answer

	signal errorOutOfSight() // an error block arrived while the user was reading further up
	signal undoRequested(string messageId)
	signal copyRequested(string messageId)
	signal loadOlderRequested()
	signal loadNewerRequested()
	signal imageClicked(var image) // a thumbnail, to be shown large
	signal cancelRequested() // the Cancel button of a delayed tool call
	signal permissionAnswered(string callId, bool allow, bool always) // from a tool card that asks for permission

	// Where the content ends. The footer sits right after the last row.
	readonly property real naturalEnd: footerItem ? footerItem.y + footerItem.height : 0
	property bool compact: false // narrower cache in a split-view tile
	readonly property int fullRetainedDistance: 2400 // px above and below the view whose rows stay instantiated
	readonly property int compactRetainedDistance: 400 // smaller cache in split-view tiles so opening many tiles stays fast
	readonly property int retainedDistance: compact ? compactRetainedDistance : fullRetainedDistance
	readonly property int olderTriggerDistance: 400 // px from top/bottom at which the next page loads by itself
	readonly property real minContentY: originY - topMargin
	readonly property real maxContentY: Math.max(minContentY, originY + contentHeight - height)

	// Flickable clamps contentY to this bound; aiming past it would chase forever.
	readonly property real boundedEnd: Math.min(naturalEnd, originY + contentHeight)
	readonly property real followTarget: Math.max(minContentY, boundedEnd - height)

	property bool wheeling: false // chasing wheelTarget; never while following
	property real wheelRemaining: 0
	readonly property real wheelTarget: Math.max(minContentY, Math.min(maxContentY, contentY + wheelRemaining))
	readonly property int wheelNotch: 120 // angleDelta of one notch, per QWheelEvent
	readonly property int wheelPixelsPerLine: 40
	readonly property int minWheelStep: 120
	readonly property real wheelStep: Math.max(minWheelStep, Application.styleHints.wheelScrollLines * wheelPixelsPerLine)
	readonly property real wheelLag: 115 // ms; exponential time constant for wheel glide
	readonly property int wheelBoostWindowMs: 200 // consecutive notches inside this window build speed
	readonly property real wheelBoostStep: 0.4
	readonly property real wheelMaxBoost: 3.0
	property real wheelBoost: 1.0
	property real lastWheelTime: 0
	property int lastWheelDirection: 0

	property bool coasting: false
	property real coastVelocity: 0 // px/s; positive scrolls down
	property real coastRemainder: 0 // sub-pixel accumulator for whole-pixel contentY steps
	property real touchVelocity: 0 // smoothed px/s during ScrollUpdate
	property real pendingTouchDelta: 0
	property real lastTouchTime: 0
	readonly property real touchVelocityAlpha: 0.45
	readonly property int touchMinSampleMs: 4
	readonly property int touchSampleTimeoutMs: 120
	readonly property real coastStartMinVelocity: 60 // px/s minimum flick velocity to start coasting
	readonly property real coastStopVelocity: 15 // px/s below which coasting stops
	readonly property real coastDecay: 0.32 // s; exponential decay time constant

	// The follow chase below does the gliding.
	function glideToEnd() {
		if (!hasNewer)
			following = true
	}

	function jumpToEnd() {
		if (!hasNewer)
			following = true
		stopScrollMotion()
		if (count > 0 && height > 0) {
			forceLayout()
			positionViewAtEnd()
			contentY = followTarget
		}
		updateBottomVisibleSeq()
	}

	function cancelJumpToEnd() {
		jumpToEndTimer.stop()
		pendingJumpToEnd = false
	}

	function scheduleJumpToEnd() {
		pendingJumpSeq = -2
		jumpToSeqTimer.stop()
		pendingJumpToEnd = true
		jumpToEndTimer.restart()
	}

	function scrollToSeq(seq) {
		cancelJumpToEnd()
		stopScrollMotion()
		if (seq < 0) {
			if (!hasNewer)
				following = true
			pendingJumpSeq = -1
			jumpToSeqTimer.restart()
			return
		}
		following = false
		pendingJumpSeq = seq
		jumpToSeqTimer.restart()
	}

	// One frame of a scroll chase toward `target`, in whole pixels and at least one per
	// frame. Every ListView layout fixes up the position, which rounds a fractional
	// contentY (qquickflickable.cpp:537-549). While a row resizes every frame, that
	// rounding undid sub-pixel steps: the chase stalled a few pixels short and only
	// finished once the rows settled, as a small late scroll.
	function scrollStep(target, frameTime) {
		const from = Math.round(contentY)
		const raw = Motion.chase(contentY, target, frameTime)
		const next = Math.round(raw)
		const step = next !== from ? next : from + Math.sign(target - from)
		const overshoots = (step - target) * (from - target) < 0 // ends up past a fractional target
		contentY = overshoots ? target : step
	}

	// Within a pixel of the target counts as there: scrolling moves in whole pixels.
	function scrollArrived(target) {
		return Math.abs(target - contentY) < 1
	}

	function stopWheel() {
		wheeling = false
		wheelRemaining = 0
	}

	function stopCoast() {
		coasting = false
		coastVelocity = 0
		coastRemainder = 0
	}

	function resetTouchTracker() {
		touchVelocity = 0
		pendingTouchDelta = 0
		lastTouchTime = Date.now()
	}

	function sampleTouchVelocity(deltaY, now) {
		const dtMs = lastTouchTime > 0 ? now - lastTouchTime : 0
		if (lastTouchTime === 0 || dtMs > touchSampleTimeoutMs) {
			touchVelocity = 0
			pendingTouchDelta = deltaY
			lastTouchTime = now
			return
		}
		pendingTouchDelta += deltaY
		if (dtMs < touchMinSampleMs)
			return
		const instant = pendingTouchDelta / (dtMs / Format.msPerSecond)
		touchVelocity = touchVelocity === 0
			? instant
			: touchVelocity + touchVelocityAlpha * (instant - touchVelocity)
		pendingTouchDelta = 0
		lastTouchTime = now
	}

	function startCoast() {
		const now = Date.now()
		if (lastTouchTime > 0 && now - lastTouchTime > touchSampleTimeoutMs) {
			touchVelocity = 0
			pendingTouchDelta = 0
			return
		}
		if (pendingTouchDelta !== 0 && lastTouchTime > 0 && now > lastTouchTime) {
			const dtMs = Math.max(touchMinSampleMs, now - lastTouchTime)
			const instant = pendingTouchDelta / (dtMs / Format.msPerSecond)
			touchVelocity = touchVelocity === 0
				? instant
				: touchVelocity + touchVelocityAlpha * (instant - touchVelocity)
			pendingTouchDelta = 0
		}
		const velocity = touchVelocity
		touchVelocity = 0
		pendingTouchDelta = 0
		if (Math.abs(velocity) <= coastStartMinVelocity)
			return
		if (velocity < 0 && contentY <= minContentY)
			return
		if (velocity > 0 && (contentY >= maxContentY || following))
			return
		following = false
		stopWheel()
		coastVelocity = velocity
		coastRemainder = 0
		coasting = true
		scrollActivity.restart()
	}

	function coastStep(frameTime) {
		scrollActivity.restart()
		const prevVelocity = coastVelocity
		const decay = Math.exp(-frameTime / coastDecay)
		coastVelocity = prevVelocity * decay
		const distance = prevVelocity * coastDecay * (1 - decay)
		const total = coastRemainder + distance
		const step = Math.trunc(total)
		coastRemainder = total - step
		if (step !== 0) {
			const next = Math.max(minContentY, Math.min(maxContentY, contentY + step))
			contentY = next
			if (next <= minContentY && coastVelocity < 0) {
				stopCoast()
				return
			}
			if (next >= maxContentY && coastVelocity > 0) {
				stopCoast()
				if (!trimmingWindow && !hasNewer)
					following = true
				return
			}
		}
		if (Math.abs(coastVelocity) < coastStopVelocity) {
			stopCoast()
			if (prevVelocity > 0 && contentY >= maxContentY && !trimmingWindow && !hasNewer)
				following = true
		}
	}

	function scrollBy(deltaY, glide) {
		scrollActivity.restart()
		if (!glide) {
			scrollTo(contentY + deltaY, false)
			return
		}
		if (deltaY > 0 && (following || contentY >= maxContentY)) {
			stopWheel()
			if (!trimmingWindow && !hasNewer)
				following = true
			return
		}
		if (deltaY < 0 && contentY <= minContentY) {
			stopWheel()
			return
		}
		following = false
		const base = wheeling && wheelRemaining * deltaY > 0 ? wheelRemaining : 0
		const desired = base + deltaY
		wheelRemaining = Math.max(minContentY - contentY, Math.min(maxContentY - contentY, desired))
		if (Math.abs(wheelRemaining) < 1) {
			stopWheel()
			if (deltaY > 0 && contentY + desired >= maxContentY) {
				contentY = maxContentY
				if (!trimmingWindow && !hasNewer)
					following = true
			}
			return
		}
		wheeling = true
	}

	// A user scroll to `y`: `glide` chases it (wheel notches), otherwise it applies at
	// once (touchpad deltas). Reaching the end hands over to following, which keeps up
	// with new content when at the tail.
	function scrollTo(y, glide) {
		scrollActivity.restart()
		if (glide) {
			scrollBy(y - contentY, true)
			return
		}
		stopWheel()
		const target = Math.max(minContentY, Math.min(maxContentY, y))
		if (y >= contentY && target >= maxContentY && !trimmingWindow && !hasNewer) {
			following = true
			return
		}
		following = false
		contentY = target
	}

	function wheelStepFrame(frameTime) {
		scrollActivity.restart()
		if (Math.abs(wheelRemaining) < 1) {
			if (wheelRemaining > 0 && contentY + wheelRemaining >= maxContentY - 1) {
				contentY = maxContentY
				if (!trimmingWindow && !hasNewer)
					following = true
			}
			stopWheel()
			return
		}
		const sign = Math.sign(wheelRemaining)
		const decay = Math.exp(-frameTime * Format.msPerSecond / wheelLag)
		const rawStep = wheelRemaining * (1 - decay)
		let step = Math.abs(wheelRemaining) <= 1.5 ? Math.round(wheelRemaining) : Math.round(rawStep)
		if (step === 0)
			step = sign
		if (Math.abs(step) > Math.abs(wheelRemaining))
			step = sign * Math.floor(Math.abs(wheelRemaining))
		const next = Math.max(minContentY, Math.min(maxContentY, contentY + step))
		wheelRemaining -= step
		contentY = next
		if (next <= minContentY && sign < 0) {
			stopWheel()
			return
		}
		if (next >= maxContentY && sign > 0) {
			stopWheel()
			if (!trimmingWindow && !hasNewer)
				following = true
			return
		}
		if (Math.abs(wheelRemaining) < 1) {
			if (sign > 0 && (contentY > maxContentY - 1 || contentY + wheelRemaining >= maxContentY - 1)) {
				contentY = maxContentY
				if (!trimmingWindow && !hasNewer)
					following = true
			}
			stopWheel()
		}
	}

	function stopScrollMotion() {
		stopWheel()
		wheelBoost = 1.0
		lastWheelTime = 0
		lastWheelDirection = 0
		stopCoast()
		touchVelocity = 0
		pendingTouchDelta = 0
		lastTouchTime = 0
	}

	function rowNearY(y, stepDir) {
		if (count === 0 || contentHeight <= 0)
			return -1
		const minY = originY
		const maxY = originY + Math.max(0, contentHeight - 1)
		const step = spacing + 2
		const probes = [y, y + stepDir * step, y - stepDir * step]
		for (let i = 0; i < probes.length; ++i) {
			const py = Math.max(minY, Math.min(maxY, probes[i]))
			const idx = indexAt(width / 2, py)
			if (idx >= 0)
				return idx
		}
		return -1
	}

	function captureAnchor() {
		if (!session || count === 0) {
			anchorSeq = -1
			anchorRowOffset = 0
			anchorOffset = 0
			return
		}
		let row = rowNearY(Math.max(originY, contentY + 2), 1)
		if (row < 0)
			row = rowNearY(contentY + height / 2, 1)
		if (row >= 0) {
			const seq = session.seqForRow(row)
			if (seq >= 0) {
				const firstRow = session.firstRowForSeq(seq)
				const item = itemAtIndex(row)
				anchorSeq = seq
				anchorRowOffset = firstRow >= 0 ? Math.max(0, row - firstRow) : 0
				anchorOffset = item ? (contentY - item.y) : 0
				return
			}
		}
		anchorSeq = -1
		anchorRowOffset = 0
		anchorOffset = 0
	}

	function restoreAnchor() {
		const targetSeq = anchorSeq
		const targetRowOffset = anchorRowOffset
		const targetOffset = anchorOffset
		anchorSeq = -1
		anchorRowOffset = 0
		anchorOffset = 0
		if (!session || count === 0)
			return
		if (following && !hasNewer) {
			forceLayout()
			positionViewAtEnd()
			contentY = followTarget
			return
		}
		if (targetSeq < 0)
			return
		const firstRow = session.firstRowForSeq(targetSeq)
		const seqRows = session.rowCountForSeq(targetSeq)
		if (firstRow < 0 || seqRows <= 0)
			return
		const row = firstRow + Math.min(targetRowOffset, seqRows - 1)
		forceLayout()
		let item = itemAtIndex(row)
		const needsReposition = !item || Math.abs((item.y + targetOffset) - contentY) >= height
		if (needsReposition) {
			positionViewAtIndex(row, ListView.Beginning)
			item = itemAtIndex(row)
		}
		if (item) {
			const desired = Math.max(minContentY, Math.min(maxContentY, item.y + targetOffset))
			if (Math.abs(desired - contentY) >= 0.5)
				contentY = desired
		}
	}

	function prepareTrimHead() {
		if (!following)
			captureAnchor()
		++trimmingGen
		trimmingWindow = true
	}

	function finishTrimHead() {
		restoreAnchor()
		const gen = trimmingGen
		Qt.callLater(() => {
			if (gen === trimmingGen) {
				updateBottomVisibleSeq()
				trimmingWindow = false
				loadOlderIfNear()
				loadNewerIfNear()
			}
		})
	}

	function prepareTrimTail() {
		++trimmingGen
		trimmingWindow = true
	}

	function finishTrimTail() {
		const gen = trimmingGen
		Qt.callLater(() => {
			if (gen === trimmingGen) {
				updateBottomVisibleSeq()
				trimmingWindow = false
				loadOlderIfNear()
				loadNewerIfNear()
			}
		})
	}

	function messageBounds(seq, visibleRow) {
		const firstRow = session.firstRowForSeq(seq)
		const seqRows = session.rowCountForSeq(seq)
		if (firstRow < 0 || seqRows <= 0) {
			const visItem = visibleRow >= 0 ? itemAtIndex(visibleRow) : null
			return visItem ? { top: visItem.y, bot: visItem.y + visItem.height } : null
		}
		const lastRow = firstRow + seqRows - 1
		let topItem = itemAtIndex(firstRow)
		let firstInst = firstRow
		for (let r = firstRow + 1; !topItem && r <= lastRow; ++r) {
			topItem = itemAtIndex(r)
			firstInst = r
		}
		let botItem = itemAtIndex(lastRow)
		let lastInst = lastRow
		for (let r = lastRow - 1; !botItem && r >= firstRow; --r) {
			botItem = itemAtIndex(r)
			lastInst = r
		}
		if (!topItem || !botItem)
			return null
		const msgTop = topItem.y - (firstInst - firstRow) * 40
		const msgBot = botItem.y + botItem.height + (lastRow - lastInst) * 40
		return { top: msgTop, bot: msgBot }
	}

	function computeIntraRatio(seq, visibleRow, viewBot) {
		const bounds = messageBounds(seq, visibleRow)
		if (!bounds)
			return 1
		return Math.max(0, Math.min(1, (viewBot - bounds.top) / Math.max(1, bounds.bot - bounds.top)))
	}

	function updateBottomVisibleSeq() {
		if (!session || count === 0 || height <= 0 || contentHeight <= 0) {
			bottomVisibleSeq = 0
			bottomIntraRatio = 0
			visibleMsgCount = 0
			return
		}
		const viewTop = contentY
		const viewBot = contentY + height
		const contentBot = originY + contentHeight - (footerItem ? footerItem.height : 0) - 1
		let idx = rowNearY(Math.min(contentBot, viewBot - 1), -1)
		let botSeq = -1
		let botSeqRow = -1
		let msgCount = 0
		let lastCountedSeq = -1
		for (let r = idx; r >= 0; --r) {
			const item = itemAtIndex(r)
			if (!item)
				break
			if (item.y + item.height <= viewTop)
				break
			if (item.y >= viewBot)
				continue
			const seq = session.seqForRow(r)
			if (seq < 0)
				continue
			if (botSeq < 0) {
				botSeq = seq
				botSeqRow = r
			}
			if (seq !== lastCountedSeq) {
				const bounds = messageBounds(seq, r)
				if (bounds) {
					const msgHeight = Math.max(1, bounds.bot - bounds.top)
					const overlap = Math.max(0, Math.min(bounds.bot, viewBot) - Math.max(bounds.top, viewTop))
					msgCount += Math.min(1, overlap / msgHeight)
				}
				lastCountedSeq = seq
			}
		}
		visibleMsgCount = msgCount

		const total = session.totalMessages ?? 0
		if (following && !hasNewer && total > 0) {
			bottomVisibleSeq = total
			bottomIntraRatio = 1
			return
		}
		if (botSeq >= 0) {
			bottomVisibleSeq = botSeq + 1
			bottomIntraRatio = computeIntraRatio(botSeq, botSeqRow, viewBot)
			return
		}
		for (let r = idx; r >= 0; --r) {
			const seq = session.seqForRow(r)
			if (seq >= 0) {
				bottomVisibleSeq = seq + 1
				bottomIntraRatio = 1
				return
			}
		}
		const endSeq = session.loadedEnd ?? 0
		if (endSeq > 0) {
			bottomVisibleSeq = endSeq
			bottomIntraRatio = 1
		} else {
			bottomVisibleSeq = 0
			bottomIntraRatio = 0
		}
	}

	clip: true
	spacing: Theme.blockSpacing
	topMargin: Theme.pagePadding
	cacheBuffer: retainedDistance
	boundsBehavior: Flickable.StopAtBounds
	acceptedButtons: Qt.NoButton // mouse drags select text; wheel, touchpad and touch still scroll

	// Whether earlier/newer messages could be asked for now. A failed load waits for a click.
	readonly property bool canLoadOlder: moreBefore && count > 0 && !loadingOlder && olderError === ""
	readonly property bool canLoadNewer: hasNewer && count > 0 && !loadingNewer && newerError === ""

	// Loads earlier messages when the top is near.
	function loadOlderIfNear() {
		if (trimmingWindow || pendingJumpToEnd || pendingJumpSeq !== -2)
			return
		const nearTop = contentY - originY < olderTriggerDistance
		if (canLoadOlder && nearTop && !following)
			loadOlderRequested()
	}

	// Loads newer messages when the bottom is near.
	function loadNewerIfNear() {
		if (trimmingWindow || pendingJumpToEnd || pendingJumpSeq !== -2)
			return
		const nearBottom = (originY + contentHeight) - (contentY + height) < olderTriggerDistance
		if (canLoadNewer && nearBottom)
			loadNewerRequested()
	}

	// The end stays on the bottom edge when the view changes height (a tile's input box comes or goes);
	// a non-following view clamps to the new end when growing so no blank gap appears below the messages.
	onSessionIdChanged: stopScrollMotion()

	Timer {
		id: jumpToEndTimer
		interval: 0
		repeat: false
		onTriggered: {
			if (!view.pendingJumpToEnd)
				return
			if (!view.following || view.hasNewer) {
				view.updateBottomVisibleSeq()
				view.pendingJumpToEnd = false
				return
			}
			view.jumpToEnd()
			view.pendingJumpToEnd = false
		}
	}

	Timer {
		id: jumpToSeqTimer
		interval: 0
		repeat: false
		onTriggered: {
			if (view.pendingJumpSeq === -2)
				return
			if (view.height <= 0)
				return
			const targetSeq = view.pendingJumpSeq
			if (targetSeq < 0) {
				view.pendingJumpSeq = -2
				view.jumpToEnd()
				return
			}
			if (!view.session || view.count === 0) {
				view.pendingJumpSeq = -2
				return
			}
			const row = view.session.firstRowForSeq(targetSeq)
			if (row < 0) {
				view.pendingJumpSeq = -2
				return
			}
			view.forceLayout()
			const loadedStart = view.session.loadedStart ?? 0
			const loadedEnd = view.session.loadedEnd ?? 0
			const mode = targetSeq <= loadedStart
				? ListView.Beginning
				: (targetSeq >= loadedEnd - 1 ? ListView.End : ListView.Center)
			view.positionViewAtIndex(row, mode)
			view.forceLayout()
			view.following = false
			view.updateBottomVisibleSeq()
			view.pendingJumpSeq = -2
			view.loadOlderIfNear()
			view.loadNewerIfNear()
		}
	}

	onSessionChanged: {
		following = !hasNewer
		pendingJumpSeq = -2
		jumpToSeqTimer.stop()
		++trimmingGen
		trimmingWindow = false
		anchorSeq = -1
		anchorRowOffset = 0
		anchorOffset = 0
		stopScrollMotion()
		bottomVisibleSeq = 0
		bottomIntraRatio = 0
		visibleMsgCount = 0
		if (session) {
			session.setFollowing(following)
			scrollScrubber.resetForSession()
			scheduleJumpToEnd()
		} else {
			cancelJumpToEnd()
			scrollScrubber.resetForSession()
		}
	}

	Connections {
		target: view.session ? view.session : null
		ignoreUnknownSignals: true

		function onWindowChanged() {
			view.updateBottomVisibleSeq()
		}
		function onAboutToTrimHead() {
			view.prepareTrimHead()
		}
		function onTrimmedHead(removedRows) {
			view.finishTrimHead()
		}
		function onAboutToTrimTail() {
			view.prepareTrimTail()
		}
		function onTrimmedTail() {
			view.finishTrimTail()
		}
		function onJumpScrollRequested(seq) {
			view.scrollToSeq(seq)
		}
	}

	Connections {
		target: view.model ? view.model : null
		function onModelReset() {
			view.stopScrollMotion()
			view.following = !view.hasNewer
			if (view.count > 0 && !view.hasNewer)
				view.scheduleJumpToEnd()
			view.updateBottomVisibleSeq()
		}
	}

	onHeightChanged: {
		if (previousHeight > 0) {
			const boundedMax = Math.max(minContentY, originY + contentHeight - height)
			if (following && !hasNewer)
				contentY = Math.max(minContentY, Math.min(boundedMax, contentY - (height - previousHeight)))
			else if (height > previousHeight && contentY > boundedMax)
				contentY = boundedMax
		} else if (height > 0 && following && !hasNewer && count > 0 && !pendingJumpToEnd && pendingJumpSeq === -2) {
			jumpToEnd()
		}
		if (height > 0 && pendingJumpSeq !== -2)
			jumpToSeqTimer.restart()
		previousHeight = height
		updateBottomVisibleSeq()
	}

	onContentYChanged: {
		updateBottomVisibleSeq()
		if (trimmingWindow || pendingJumpToEnd || pendingJumpSeq !== -2)
			return
		loadOlderIfNear()
		loadNewerIfNear()
	}
	onCountChanged: updateBottomVisibleSeq()
	onContentHeightChanged: updateBottomVisibleSeq()
	onMoreBeforeChanged: loadOlderIfNear()
	onLoadingOlderChanged: loadOlderIfNear()
	onHasNewerChanged: {
		if (hasNewer && following)
			following = false
		loadNewerIfNear()
		updateBottomVisibleSeq()
	}
	onLoadingNewerChanged: loadNewerIfNear()

	header: Item {
		width: view.width
		height: view.moreBefore ? pill.height + Theme.blockSpacing : 0
		clip: true

		OlderPill {
			id: pill
			width: parent.width
			loading: view.loadingOlder
			error: view.olderError
			onClicked: view.loadOlderRequested()
		}
	}

	// Bottom padding and newer-page loader. A footer rather than bottomMargin, so its
	// position marks the exact end of the rows.
	footer: Item {
		id: chatFooter
		width: view.width
		readonly property real newerHeight: view.hasNewer ? newerPill.height + Theme.blockSpacing : 0
		readonly property real compactHeight: compactionStream.shown ? compactionStream.height + Theme.blockSpacing : 0
		height: newerHeight + compactHeight + Theme.pagePadding

		NewerPill {
			id: newerPill
			y: Theme.blockSpacing
			width: parent.width
			visible: view.hasNewer
			loading: view.loadingNewer
			error: view.newerError
			onClicked: view.loadNewerRequested()
		}

		CompactionStreamBlock {
			id: compactionStream
			x: (parent.width - view.columnWidth) / 2
			y: Theme.blockSpacing + chatFooter.newerHeight
			width: view.columnWidth
			session: view.session
		}
	}

	Item {
		id: scrollScrubber
		objectName: "chatScrollBar"
		parent: view
		// Keep the 6px thumb clear of the frameless window's 6px right resize edge.
		x: view.width - width - 6
		y: 0
		width: 14
		height: view.height
		z: 5

		property bool pressed: false
		property real dragFraction: 0
		property real grabOffset: 0
		readonly property bool hovered: scrubberHover.hovered
		readonly property bool active: pressed || hovered || view.dragging || view.wheeling || view.coasting || scrollActivity.running
		readonly property int totalMsgs: view.session ? (view.session.totalMessages ?? 0) : 0
		readonly property int loadedStartSeq: view.session ? (view.session.loadedStart ?? 0) : 0
		readonly property int loadedEndSeq: view.session ? (view.session.loadedEnd ?? 0) : 0
		readonly property bool windowed: view.moreBefore || view.hasNewer
		readonly property bool scrollable: windowed || view.contentHeight > view.height + 1
		readonly property int scrubTargetSeq: totalMsgs > 0
			? Math.max(1, Math.min(totalMsgs, Math.round(dragFraction * (totalMsgs - 1)) + 1))
			: 0

		readonly property bool sessionJumping: view.session ? (view.session.jumping === true) : false
		readonly property bool frozen: view.trimmingWindow || view.prepending || view.pendingJumpToEnd || view.pendingJumpSeq !== -2 || sessionJumping
		readonly property real contentSpan: Math.max(1, view.maxContentY - view.minContentY)
		readonly property real localFraction: view.contentHeight > view.height + 1
			? Math.max(0, Math.min(1, (view.contentY - view.minContentY) / contentSpan))
			: (windowed ? 0.5 : 0)
		readonly property real rawDisplayFraction: {
			if (windowed && totalMsgs > 0) {
				if (view.following && !view.hasNewer)
					return 1.0
				if (view.bottomVisibleSeq <= 0)
					return Math.max(0, Math.min(1, loadedEndSeq / totalMsgs))
				return Math.max(0, Math.min(1, (view.bottomVisibleSeq - 1 + view.bottomIntraRatio) / totalMsgs))
			}
			return localFraction
		}
		readonly property real rawSizeRatio: {
			if (!scrollable)
				return 1
			if (windowed && totalMsgs > 0)
				return Math.max(0.04, Math.min(1, (view.visibleMsgCount > 0 ? view.visibleMsgCount : 1) / totalMsgs))
			return Math.min(1, view.height / Math.max(1, view.contentHeight))
		}
		property real settledDisplayFraction: 0
		property real settledSizeRatio: 1
		readonly property real displayFraction: frozen ? settledDisplayFraction : rawDisplayFraction
		readonly property real sizeRatio: frozen ? settledSizeRatio : rawSizeRatio

		function resetForSession() {
			pressed = false
			dragFraction = 0
			settledDisplayFraction = view.session
				? ((view.following && !view.hasNewer && totalMsgs > 0) ? 1.0 : rawDisplayFraction)
				: 0
			settledSizeRatio = view.session ? rawSizeRatio : 1
		}

		onRawDisplayFractionChanged: {
			if (!frozen)
				settledDisplayFraction = rawDisplayFraction
		}
		onRawSizeRatioChanged: {
			if (!frozen)
				settledSizeRatio = rawSizeRatio
		}
		onFrozenChanged: {
			if (!frozen) {
				view.updateBottomVisibleSeq()
				settledDisplayFraction = rawDisplayFraction
				settledSizeRatio = rawSizeRatio
			}
		}
		Component.onCompleted: {
			settledDisplayFraction = rawDisplayFraction
			settledSizeRatio = rawSizeRatio
		}
		readonly property real thumbHeight: scrollable
			? Math.min(height, Math.max(28, height * sizeRatio))
			: height
		readonly property real maxThumbY: Math.max(0, height - thumbHeight)
		readonly property real activeFraction: pressed ? dragFraction : displayFraction

		HoverHandler {
			id: scrubberHover
			enabled: scrollScrubber.scrollable
		}

		MouseArea {
			id: scrubberMouse
			anchors.fill: parent
			enabled: scrollScrubber.scrollable
			hoverEnabled: true
			acceptedButtons: Qt.LeftButton
			cursorShape: scrollScrubber.scrollable ? Qt.PointingHandCursor : Qt.ArrowCursor

			function fractionForY(mouseY, offset) {
				if (scrollScrubber.maxThumbY <= 0)
					return 0
				return Math.max(0, Math.min(1, (mouseY - offset) / scrollScrubber.maxThumbY))
			}

			onPressed: mouse => {
				view.stopWheel()
				view.stopCoast()
				view.following = false
				const onHandle = mouse.y >= handle.y && mouse.y <= handle.y + handle.height
				scrollScrubber.grabOffset = onHandle ? (mouse.y - handle.y) : (handle.height / 2)
				scrollScrubber.dragFraction = fractionForY(mouse.y, scrollScrubber.grabOffset)
				scrollScrubber.pressed = true
				if (!scrollScrubber.windowed && view.contentHeight > view.height + 1) {
					view.contentY = view.minContentY + scrollScrubber.dragFraction * scrollScrubber.contentSpan
				}
			}

			onPositionChanged: mouse => {
				if (!scrollScrubber.pressed)
					return
				scrollScrubber.dragFraction = fractionForY(mouse.y, scrollScrubber.grabOffset)
				if (!scrollScrubber.windowed && view.contentHeight > view.height + 1) {
					view.contentY = view.minContentY + scrollScrubber.dragFraction * scrollScrubber.contentSpan
				}
			}

			onReleased: {
				if (!scrollScrubber.pressed)
					return
				if (scrollScrubber.windowed && view.session) {
					scrollScrubber.settledDisplayFraction = scrollScrubber.dragFraction
					const target = scrollScrubber.scrubTargetSeq
					if (target >= scrollScrubber.totalMsgs && typeof view.session.jumpToLatest === "function") {
						view.session.jumpToLatest()
					} else if (target > 0 && typeof view.session.jumpToMessage === "function") {
						view.session.jumpToMessage(target)
					}
					scrollScrubber.pressed = false
				} else {
					scrollScrubber.pressed = false
					view.following = !view.trimmingWindow && !view.hasNewer && view.atYEnd
				}
			}

			onCanceled: {
				scrollScrubber.pressed = false
			}
		}

		// Basic's handle takes the system palette; this one follows Theme.
		ScrollHandle {
			id: handle
			anchors.right: parent.right
			width: thickness
			height: scrollScrubber.thumbHeight
			y: scrollScrubber.activeFraction * scrollScrubber.maxThumbY
			pressed: scrollScrubber.pressed
			opacity: 0

			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

			states: State {
				name: "shown"
				when: scrollScrubber.active && scrollScrubber.scrollable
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

		Rectangle {
			id: scrubTip
			visible: scrollScrubber.pressed && scrollScrubber.totalMsgs > 0
			anchors { right: handle.left; rightMargin: 8 }
			y: Math.max(4, Math.min(scrollScrubber.height - height - 4, handle.y + (handle.height - height) / 2))
			width: scrubTipLabel.implicitWidth + 16
			height: scrubTipLabel.implicitHeight + 8
			radius: Theme.radiusSmall
			color: Theme.surface
			border.color: Theme.border

			Text {
				id: scrubTipLabel
				textFormat: Text.PlainText
				anchors.centerIn: parent
				text: qsTr("%1 / %2").arg(scrollScrubber.scrubTargetSeq).arg(scrollScrubber.totalMsgs)
				color: Theme.text
				font { family: Theme.monoFamily; pixelSize: Theme.smallFontSize }
			}
		}
	}

	// Takes every wheel event and tells wheel from touchpad by the deltas, not the
	// device: on Wayland, Qt reports a mouse wheel as the seat's "touchpad" device.
	WheelHandler {
		acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
		onWheel: event => {
			// Like Flickable: a scroll phase means a touchpad gesture, whose pixel deltas
			// follow the fingers. Its Begin and End carry no delta.
			const gesture = event.phase !== Qt.NoScrollPhase
			if (gesture) {
				switch (event.phase) {
				case Qt.ScrollBegin:
					view.stopCoast()
					view.stopWheel()
					view.resetTouchTracker()
					if (event.pixelDelta.y !== 0)
						view.scrollTo(view.contentY - event.pixelDelta.y, false)
					return
				case Qt.ScrollUpdate:
					if (event.pixelDelta.y !== 0) {
						const deltaY = -event.pixelDelta.y
						// Fingers moving against the coast stop it at once, also when the platform
						// sent no ScrollBegin for this gesture.
						if (view.coasting && deltaY * view.coastVelocity < 0)
							view.stopCoast()
						view.scrollTo(view.contentY + deltaY, false)
						view.sampleTouchVelocity(deltaY, Date.now())
					}
					return
				case Qt.ScrollMomentum:
					view.stopCoast()
					view.touchVelocity = 0
					view.pendingTouchDelta = 0
					if (event.pixelDelta.y !== 0)
						view.scrollTo(view.contentY - event.pixelDelta.y, false)
					return
				case Qt.ScrollEnd:
					if (event.pixelDelta.y !== 0) {
						const deltaY = -event.pixelDelta.y
						view.scrollTo(view.contentY + deltaY, false)
						view.sampleTouchVelocity(deltaY, Date.now())
					}
					view.startCoast()
					return
				}
				return
			}
			if (event.angleDelta.y === 0) // horizontal only
				return
			view.stopCoast()
			const now = Date.now()
			const dir = Math.sign(event.angleDelta.y)
			if (dir === view.lastWheelDirection && view.lastWheelTime > 0 && now - view.lastWheelTime <= view.wheelBoostWindowMs) {
				const notchShare = Math.min(1, Math.abs(event.angleDelta.y) / view.wheelNotch)
				view.wheelBoost = Math.min(view.wheelMaxBoost, view.wheelBoost + view.wheelBoostStep * notchShare)
			} else {
				view.wheelBoost = 1.0
			}
			view.lastWheelTime = now
			// A notch against the running chase starts from where the content is: the remaining
			// old-direction distance is dropped, so the view turns around at once.
			const reversed = dir !== view.lastWheelDirection
			view.lastWheelDirection = dir
			if (reversed)
				view.wheelRemaining = 0
			const deltaY = -event.angleDelta.y / view.wheelNotch * view.wheelStep * view.wheelBoost
			view.scrollBy(deltaY, true)
		}
	}

	// Keeps the scroll bar shown while wheel or touchpad scrolling goes on; setting
	// contentY directly does not make Flickable report movement.
	Timer {
		id: scrollActivity
		interval: Motion.standard
	}

	FrameAnimation {
		running: view.wheeling
		onTriggered: view.wheelStepFrame(frameTime)
	}

	FrameAnimation {
		running: view.coasting
		onTriggered: view.coastStep(frameTime)
	}

	onMovementStarted: {
		stopWheel()
		stopCoast()
		following = false
	}
	onMovementEnded: {
		if (!trimmingWindow)
			following = !hasNewer && atYEnd
	}

	onFollowingChanged: {
		if (session)
			session.setFollowing(following)
		if (!following) {
			cancelJumpToEnd()
			return
		}
		stopWheel()
		stopCoast()
		updateBottomVisibleSeq()
	}
	FrameAnimation {
		running: view.following && !view.hasNewer && !view.scrollArrived(view.followTarget)
		onTriggered: view.scrollStep(view.followTarget, frameTime)
	}

	// Rows animate their own entrance (Block.qml).
	delegate: DelegateChooser {
		role: "kind"

		DelegateChoice { roleValue: "user"; UserBlock {} }
		DelegateChoice { roleValue: "image"; ImageBlock {} }
		DelegateChoice { roleValue: "reasoning"; ReasoningBlock {} }
		DelegateChoice { roleValue: "markdown"; MarkdownBlock {} }
		DelegateChoice { roleValue: "table"; TableBlock {} }
		DelegateChoice { roleValue: "code"; CodeBlock {} }
		DelegateChoice { roleValue: "tool"; ToolBlock {} }
		DelegateChoice { roleValue: "error"; ErrorBlock {} }
		DelegateChoice { roleValue: "meta"; MetaBlock {} }
	}
}
