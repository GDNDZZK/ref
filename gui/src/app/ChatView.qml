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
// Smooth vertical scrolling (wheel boost, reversal, touchpad coasting) is handled by SmoothScroller.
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
	property int previewEpoch: 0
	property bool previewsAllowed: true
	property string sessionId // the session whose pictures the rows show
	property var session: null
	property bool readOnly: false
	property bool trimmingWindow: false
	property bool prependingAnchor: false
	property bool settlingPrepend: false
	property bool settlingAppend: false
	property int settlePrependGen: 0
	property int settleAppendGen: 0
	property real lastScrollContentY: 0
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
	property real scrollProgress: 0 // 0..1 message-coordinate progress A / (A + B)
	property bool pendingJumpToEnd: false
	property int pendingJumpSeq: -2 // -2 = none, -1 = end, >= 0 = target seq
	readonly property bool prepending: loadingOlder // rows added now are earlier history
	readonly property bool appendingPage: loadingNewer // rows added now are newer history page
	property int permissionCount: 0 // tool calls waiting for the user's answer
	property var agents: [] // the configured agents, for the colors of the reply lines
	property var knownSessions: ({})
	property bool batchRemoving: false // rows at the tail are leaving (undo): they fade out in place while the view moves to the new end
	property bool batchLargeJump: false // the new end is over a screen away: the rows dissolve and the view cuts there
	property int batchRemovalGen: 0
	property bool undoSettling: false // the calm reveal after a large jump
	readonly property real batchGlideMinDistance: 1 // px; a shorter way is not scrolled
	readonly property real settleStartOpacity: 0.2

	signal errorOutOfSight() // an error block arrived while the user was reading further up
	signal undoRequested(string messageId)
	signal copyRequested(string messageId)
	signal sessionRequested(string sessionId, var target)
	signal sessionLookupRequested(string query)
	signal loadOlderRequested()
	signal loadNewerRequested()
	signal imageClicked(var image) // a thumbnail, to be shown large
	signal goalFileClicked(string messageId, string callId, string path)
	signal cancelRequested() // the Cancel button of a delayed tool call
	signal runNowRequested(string callId) // the Run now button of a delayed tool call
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

	readonly property bool wheeling: scroller.wheeling
	readonly property real wheelRemaining: scroller.wheelRemaining
	readonly property real wheelTarget: scroller.wheelTarget
	readonly property real wheelStep: scroller.wheelStep
	readonly property real wheelBoost: scroller.wheelBoost
	readonly property bool coasting: scroller.coasting
	readonly property real coastVelocity: scroller.coastVelocity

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
		lastScrollContentY = contentY
		updateScrollMetrics()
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
	function resolveSessionId(idOrName) {
		return SessionTools.resolveSessionId(knownSessions, idOrName)
	}
	function resolveSessionLabel(idOrName, fallback) {
		return SessionTools.displayLabel(knownSessions, idOrName, fallback)
	}
	function requestSessionLookup(rawQuery) {
		if (typeof rawQuery !== "string")
			return
		const key = rawQuery.trim()
		if (key !== "" && resolveSessionId(key) === "")
			sessionLookupRequested(key)
	}

	function consumePendingJump() {
		if (!session || typeof session.pendingJumpSeq !== "number")
			return
		const seq = session.pendingJumpSeq
		if (seq < -1)
			return
		if (typeof session.clearPendingJumpSeq === "function")
			session.clearPendingJumpSeq(seq)
		scrollToSeq(seq)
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

	function stopWheel() { scroller.stopWheel() }
	function stopCoast() { scroller.stopCoast() }
	function scrollBy(deltaY, glide) { scroller.scrollBy(deltaY, glide) }
	function scrollTo(y, glide) { scroller.scrollTo(y, glide) }
	function stopScrollMotion() { scroller.stop() }

	function rowNearY(y, stepDir) {
		if (count === 0 || contentHeight <= 0)
			return -1
		const minY = originY
		const maxY = originY + Math.max(0, contentHeight - 1)
		const step = Math.max(spacing, Theme.blockSpacing) + 2
		const probes = [y, y + stepDir * step, y - stepDir * step]
		for (let i = 0; i < probes.length; ++i) {
			const py = Math.max(minY, Math.min(maxY, probes[i]))
			const idx = indexAt(width / 2, py)
			if (idx >= 0)
				return idx
		}
		return -1
	}

	function capturePreviewAnchor() {
		// loadingOlder includes the network wait. Only the actual prepend owns the reading anchor.
		if (following || trimmingWindow || prependingAnchor || batchRemoving || pendingJumpToEnd || pendingJumpSeq !== -2 || anchorSeq >= 0)
			return false
		captureAnchor()
		return anchorSeq >= 0
	}

	function captureAnchor() {
		if (!session || count === 0) {
			anchorSeq = -1
			anchorRowOffset = 0
			anchorOffset = 0
			return
		}
		const rowsTop = originY + (headerItem ? headerItem.height : 0)
		let row = rowNearY(Math.max(rowsTop, contentY + 2), 1)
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

	function restoreAnchor(forceReposition = false) {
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
		let item = null
		if (forceReposition === true) {
			positionViewAtIndex(row, ListView.Beginning)
			forceLayout()
			item = itemAtIndex(row)
		} else {
			forceLayout()
			item = itemAtIndex(row)
			const needsReposition = !item || Math.abs((item.y + targetOffset) - contentY) >= height
			if (needsReposition) {
				positionViewAtIndex(row, ListView.Beginning)
				forceLayout()
				item = itemAtIndex(row)
			}
		}
		if (item) {
			const desired = Math.max(minContentY, Math.min(maxContentY, item.y + targetOffset))
			if (forceReposition === true || Math.abs(desired - contentY) >= 0.5)
				contentY = desired
		}
		lastScrollContentY = contentY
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
				lastScrollContentY = contentY
				updateScrollMetrics()
				trimmingWindow = false
			}
		})
	}

	function preparePrependPage() {
		stopScrollMotion()
		following = false
		captureAnchor()
		++trimmingGen
		trimmingWindow = true
		prependingAnchor = true
	}

	function finishPrependPage() {
		prependingAnchor = false
		restoreAnchor(true)
		const gen = trimmingGen
		Qt.callLater(() => {
			if (gen === trimmingGen) {
				lastScrollContentY = contentY
				updateScrollMetrics()
				trimmingWindow = false
			}
		})
	}

	// Where the content ends once row `first` and the rows after it are gone; null if the row before them is not instantiated.
	function endAfterRemoving(first) {
		const footerHeight = footerItem ? footerItem.height : 0
		if (first === 0)
			return originY + (headerItem ? headerItem.height : 0) + footerHeight
		const lastKept = itemAtIndex(first - 1)
		return lastKept ? lastKept.y + lastKept.height + footerHeight : null
	}

	// Rows at the tail leave (undo). They fade out at their height while the view glides to the
	// new end, so no row shrinks against the layout. A new end over a screen away is not glided to across blank
	// space: the rows dissolve, then the view cuts to the end and fades in.
	function startBatchRemoval(first) {
		cancelBatchRemoval()
		cancelJumpToEnd()
		stopScrollMotion()

		const endY = endAfterRemoving(first)
		const endUnknown = endY === null
		const targetY = endUnknown ? contentY : Math.max(minContentY, endY - height)
		const scrollDistance = Math.max(0, contentY - targetY)
		batchLargeJump = endUnknown || scrollDistance > height
		batchRemoving = true

		if (!batchLargeJump && scrollDistance > batchGlideMinDistance) {
			undoGlideAnim.from = contentY
			undoGlideAnim.to = targetY
			undoGlideAnim.restart()
			return
		}
		batchFinishTimer.restart()
	}

	// The rows are released to go; a large jump then cuts to the new end.
	function finishBatchRemoval() {
		if (!batchRemoving)
			return
		const largeJump = batchLargeJump
		const gen = batchRemovalGen
		batchRemoving = false
		batchLargeJump = false
		lastScrollContentY = contentY
		updateScrollMetrics()
		if (!largeJump)
			return
		Qt.callLater(() => {
			if (gen !== batchRemovalGen)
				return
			jumpToEnd()
			undoSettling = true
			settleRevealAnim.restart()
		})
	}

	function cancelBatchRemoval() {
		++batchRemovalGen
		batchLargeJump = false
		batchRemoving = false // before the animations stop: their finished signal must find nothing to finish
		batchFinishTimer.stop()
		undoGlideAnim.stop()
		settleRevealAnim.stop()
		undoSettling = false
		contentItem.opacity = 1
	}

	function instantiatedSeqBounds(idx, seq, firstRow, lastRow) {
		let firstInst = idx
		let topItem = itemAtIndex(idx)
		while (firstInst > firstRow) {
			const prev = itemAtIndex(firstInst - 1)
			if (!prev || session.seqForRow(firstInst - 1) !== seq)
				break
			--firstInst
			topItem = prev
		}
		let lastInst = idx
		let botItem = itemAtIndex(idx)
		while (lastInst < lastRow) {
			const next = itemAtIndex(lastInst + 1)
			if (!next || session.seqForRow(lastInst + 1) !== seq)
				break
			++lastInst
			botItem = next
		}
		return { firstInst: firstInst, lastInst: lastInst, topItem: topItem, botItem: botItem }
	}

	function intraMessageCoord(idx, seq, y) {
		const firstRow = session.firstRowForSeq(seq)
		const seqRows = session.rowCountForSeq(seq)
		if (firstRow < 0 || seqRows <= 0) {
			const item = itemAtIndex(idx)
			return item ? seq + Math.max(0, Math.min(1, (y - item.y) / Math.max(1, item.height))) : seq
		}
		const lastRow = firstRow + seqRows - 1
		const span = instantiatedSeqBounds(idx, seq, firstRow, lastRow)
		if (span.firstInst === firstRow && span.lastInst === lastRow) {
			const msgTop = span.topItem.y
			const msgBot = span.botItem.y + span.botItem.height
			return seq + Math.max(0, Math.min(1, (y - msgTop) / Math.max(1, msgBot - msgTop)))
		}
		if (y <= span.topItem.y)
			return seq + Math.max(0, Math.min(1, (span.firstInst - firstRow) / seqRows))
		if (y >= span.botItem.y + span.botItem.height)
			return seq + Math.max(0, Math.min(1, (span.lastInst - firstRow + 1) / seqRows))
		for (let k = span.firstInst; k <= span.lastInst; ++k) {
			const rowItem = itemAtIndex(k)
			if (!rowItem)
				continue
			if (y < rowItem.y)
				return seq + (k - firstRow) / seqRows
			if (y <= rowItem.y + rowItem.height) {
				const inRow = Math.max(0, Math.min(1, (y - rowItem.y) / Math.max(1, rowItem.height)))
				return seq + (k - firstRow + inRow) / seqRows
			}
		}
		return seq + Math.max(0, Math.min(1, (span.lastInst - firstRow + 1) / seqRows))
	}

	function gapCoordBefore(idx, seq, y) {
		const prevItem = itemAtIndex(idx - 1)
		if (prevItem && session.seqForRow(idx - 1) === seq)
			return intraMessageCoord(idx, seq, y)
		return seq
	}

	function gapCoordAfter(idx, seq, y) {
		const nextItem = itemAtIndex(idx + 1)
		if (nextItem && session.seqForRow(idx + 1) === seq)
			return intraMessageCoord(idx, seq, y)
		return seq + 1
	}

	function messageCoordAt(y, stepDir) {
		if (!session || count === 0 || height <= 0 || contentHeight <= 0)
			return -1
		const rowsTop = originY + (headerItem ? headerItem.height : 0)
		const rowsBot = originY + contentHeight - (footerItem ? footerItem.height : 0)
		if (y <= rowsTop)
			return session.loadedStart ?? 0
		if (y >= rowsBot)
			return session.loadedEnd ?? 0
		const clampedY = Math.max(rowsTop, Math.min(Math.max(rowsTop, rowsBot - 1), y))
		const idx = rowNearY(clampedY, stepDir)
		if (idx < 0)
			return -1
		const item = itemAtIndex(idx)
		if (!item)
			return -1
		const seq = session.seqForRow(idx)
		if (seq < 0)
			return session.loadedEnd ?? 0
		if (y <= item.y && idx === 0)
			return seq
		if (y < item.y)
			return gapCoordBefore(idx, seq, y)
		if (y >= item.y + item.height) {
			if (idx === count - 1)
				return seq + 1
			return gapCoordAfter(idx, seq, y)
		}
		return intraMessageCoord(idx, seq, y)
	}

	function updateScrollMetrics() {
		if (!session || count === 0 || height <= 0 || contentHeight <= 0) {
			bottomVisibleSeq = 0
			scrollProgress = 0
			return
		}
		const total = session.totalMessages ?? 0
		const viewTop = contentY
		const viewBot = contentY + height
		const contentBot = originY + contentHeight - (footerItem ? footerItem.height : 0) - 1
		const idx = rowNearY(Math.min(contentBot, viewBot - 1), -1)
		let botSeq = -1
		for (let r = idx; r >= 0; --r) {
			const item = itemAtIndex(r)
			if (!item || item.y + item.height <= viewTop)
				break
			if (item.y >= viewBot)
				continue
			const seq = session.seqForRow(r)
			if (seq >= 0) {
				botSeq = seq
				break
			}
		}
		if (following && !hasNewer && total > 0) {
			bottomVisibleSeq = total
			scrollProgress = 1
			return
		}
		if (total > 0) {
			const posTop = messageCoordAt(viewTop, 1)
			const posBot = messageCoordAt(viewBot, -1)
			if (posTop >= 0 && posBot >= 0) {
				const a = Math.max(0, Math.min(total, posTop))
				const b = Math.max(0, Math.min(total, total - posBot))
				scrollProgress = (a + b <= 0) ? 1 : Math.max(0, Math.min(1, a / (a + b)))
			}
		} else {
			scrollProgress = 0
		}
		if (botSeq >= 0) {
			bottomVisibleSeq = botSeq + 1
			return
		}
		for (let r = idx; r >= 0; --r) {
			const seq = session.seqForRow(r)
			if (seq >= 0) {
				bottomVisibleSeq = seq + 1
				return
			}
		}
		const endSeq = session.loadedEnd ?? 0
		bottomVisibleSeq = endSeq > 0 ? endSeq : 0
	}

	clip: true
	spacing: 0 // each Block owns its bottom gap (Theme.blockSpacing, or Theme.metaGap before its meta row)
	topMargin: Theme.pagePadding
	cacheBuffer: retainedDistance
	boundsBehavior: Flickable.StopAtBounds
	acceptedButtons: Qt.NoButton // mouse drags select text; wheel, touchpad and touch still scroll

	// Whether earlier/newer messages could be asked for now. A failed load waits for a click.
	readonly property bool canLoadOlder: moreBefore && count > 0 && !loadingOlder && olderError === ""
	readonly property bool canLoadNewer: hasNewer && count > 0 && !loadingNewer && newerError === ""

	// Loads earlier messages when the top is near.
	function loadOlderIfNear() {
		if (trimmingWindow || settlingPrepend || pendingJumpToEnd || pendingJumpSeq !== -2)
			return
		const nearTop = contentY - originY < olderTriggerDistance
		if (canLoadOlder && nearTop && !following)
			loadOlderRequested()
	}

	// Loads newer messages when the bottom is near.
	function loadNewerIfNear() {
		if (trimmingWindow || settlingAppend || pendingJumpToEnd || pendingJumpSeq !== -2)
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
				view.updateScrollMetrics()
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
			view.lastScrollContentY = view.contentY
			view.updateScrollMetrics()
			view.pendingJumpSeq = -2
		}
	}

	Timer {
		id: batchFinishTimer
		interval: Motion.quick
		repeat: false
		onTriggered: view.finishBatchRemoval()
	}

	NumberAnimation {
		id: undoGlideAnim
		target: view
		property: "contentY"
		duration: Motion.standard
		easing.type: Easing.OutCubic
		onFinished: view.finishBatchRemoval()
	}

	NumberAnimation {
		id: settleRevealAnim
		target: view.contentItem
		property: "opacity"
		from: view.settleStartOpacity
		to: 1
		duration: Motion.standard
		easing.type: Easing.OutCubic
		onFinished: view.undoSettling = false
	}

	onSessionChanged: {
		following = !hasNewer
		pendingJumpSeq = -2
		jumpToSeqTimer.stop()
		++trimmingGen
		trimmingWindow = false
		prependingAnchor = false
		++settlePrependGen
		++settleAppendGen
		settlingPrepend = false
		settlingAppend = false
		lastScrollContentY = contentY
		anchorSeq = -1
		anchorRowOffset = 0
		anchorOffset = 0
		stopScrollMotion()
		cancelBatchRemoval()
		bottomVisibleSeq = 0
		scrollProgress = 0
		if (session) {
			session.setFollowing(following)
			scrollScrubber.resetForSession()
			scheduleJumpToEnd()
			consumePendingJump()
		} else {
			cancelJumpToEnd()
			scrollScrubber.resetForSession()
		}
	}

	Connections {
		target: view.session ? view.session : null
		ignoreUnknownSignals: true

		function onWindowChanged() {
			view.updateScrollMetrics()
		}
		function onAboutToTrimHead() {
			view.prepareTrimHead()
		}
		function onTrimmedHead(removedRows) {
			view.finishTrimHead()
		}
		function onAboutToPrependPage() {
			view.preparePrependPage()
		}
		function onPrependedPage() {
			view.finishPrependPage()
		}
		function onJumpScrollRequested(seq) {
			if (view.session && typeof view.session.clearPendingJumpSeq === "function")
				view.session.clearPendingJumpSeq(seq)
			view.scrollToSeq(seq)
		}
	}

	Connections {
		target: view.model ? view.model : null
		// Removing the rows at the end is an undo; rows elsewhere (the agent-switch reminder, a rewritten history
		// replacing rows in the middle) keep the row's own exit.
		function onRowsAboutToBeRemoved(removedParent, first, last) {
			if (view.trimmingWindow || view.prepending || view.settlingPrepend || view.appendingPage)
				return
			if (last === view.count - 1)
				view.startBatchRemoval(first)
		}
		// A rewritten history removes rows and inserts new ones at once; the rows' own exit suits that.
		function onRowsInserted() {
			if (view.batchRemoving)
				view.cancelBatchRemoval()
		}
		function onModelReset() {
			if (view.prependingAnchor) {
				view.cancelBatchRemoval()
				view.stopScrollMotion()
				return
			}
			view.cancelBatchRemoval()
			view.stopScrollMotion()
			++view.settlePrependGen
			++view.settleAppendGen
			view.settlingPrepend = false
			view.settlingAppend = false
			view.lastScrollContentY = view.contentY
			if (view.pendingJumpSeq === -2) {
				view.following = !view.hasNewer
				if (view.count > 0 && !view.hasNewer)
					view.scheduleJumpToEnd()
			}
			view.consumePendingJump()
			view.updateScrollMetrics()
		}
	}

	Component.onCompleted: consumePendingJump()
	onModelChanged: consumePendingJump()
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
		updateScrollMetrics()
	}

	onContentYChanged: {
		const prevY = lastScrollContentY
		lastScrollContentY = contentY
		updateScrollMetrics()
		if (trimmingWindow || pendingJumpToEnd || pendingJumpSeq !== -2)
			return
		const userScrolling = scroller.userScrolling || dragging || flicking
		if (!userScrolling)
			return
		if (contentY < prevY)
			loadOlderIfNear()
		else if (contentY > prevY)
			loadNewerIfNear()
	}
	onCountChanged: updateScrollMetrics()
	onContentHeightChanged: updateScrollMetrics()
	onLoadingOlderChanged: {
		++settlePrependGen
		if (loadingOlder) {
			settlingPrepend = true
			return
		}
		const gen = settlePrependGen
		Qt.callLater(() => {
			if (gen !== view.settlePrependGen || view.loadingOlder)
				return
			if (view.count > 0 && view.height > 0)
				view.forceLayout()
			view.lastScrollContentY = view.contentY
			view.updateScrollMetrics()
			view.settlingPrepend = false
		})
	}
	onHasNewerChanged: {
		if (hasNewer && following)
			following = false
		updateScrollMetrics()
	}
	onLoadingNewerChanged: {
		++settleAppendGen
		if (loadingNewer) {
			settlingAppend = true
			return
		}
		const gen = settleAppendGen
		Qt.callLater(() => {
			if (gen !== view.settleAppendGen || view.loadingNewer)
				return
			if (view.count > 0 && view.height > 0)
				view.forceLayout()
			view.lastScrollContentY = view.contentY
			view.updateScrollMetrics()
			view.settlingAppend = false
		})
	}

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
		readonly property bool active: pressed || hovered || view.dragging || scroller.active
		readonly property int totalMsgs: view.session ? (view.session.totalMessages ?? 0) : 0
		readonly property int loadedStartSeq: view.session ? (view.session.loadedStart ?? 0) : 0
		readonly property int loadedEndSeq: view.session ? (view.session.loadedEnd ?? 0) : 0
		readonly property bool windowed: view.moreBefore || view.hasNewer
		readonly property bool scrollable: windowed || view.contentHeight > view.height + 1
		readonly property real nominalMessageHeight: 120
		readonly property real minSizeRatio: 0.04
		readonly property real maxSizeRatio: 0.85
		readonly property int scrubTargetSeq: totalMsgs > 0
			? Math.max(1, Math.min(totalMsgs, Math.round(dragFraction * (totalMsgs - 1)) + 1))
			: 0

		readonly property bool sessionJumping: view.session ? (view.session.jumping === true) : false
		readonly property bool frozen: view.trimmingWindow || view.prepending || view.settlingPrepend || view.pendingJumpToEnd || view.pendingJumpSeq !== -2 || sessionJumping || view.batchRemoving || view.undoSettling
		readonly property real contentSpan: Math.max(1, view.maxContentY - view.minContentY)
		readonly property real localFraction: view.contentHeight > view.height + 1
			? Math.max(0, Math.min(1, (view.contentY - view.minContentY) / contentSpan))
			: (windowed ? 0.5 : 0)
		readonly property real rawDisplayFraction: {
			if (totalMsgs > 0) {
				if (view.following && !view.hasNewer)
					return 1.0
				return view.scrollProgress
			}
			return localFraction
		}
		readonly property real rawSizeRatio: {
			if (!scrollable)
				return 1
			if (totalMsgs > 0)
				return Math.max(minSizeRatio, Math.min(maxSizeRatio, Math.max(1, view.height / nominalMessageHeight) / totalMsgs))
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
				view.updateScrollMetrics()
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

	SmoothScroller {
		id: scroller
		parent: view
		target: view
		followMode: view.following
		canEngageFollow: !view.trimmingWindow && !view.hasNewer
		onFollowEngaged: {
			if (!view.trimmingWindow && !view.hasNewer)
				view.following = true
		}
		onFollowReleased: view.following = false
		onBoundaryOverscroll: direction => {
			if (direction < 0)
				view.loadOlderIfNear()
			else if (direction > 0)
				view.loadNewerIfNear()
		}
	}

	onMovementStarted: {
		scroller.stopWheel()
		scroller.stopCoast()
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
		scroller.stopWheel()
		scroller.stopCoast()
		updateScrollMetrics()
	}
	FrameAnimation {
		running: view.following && !view.hasNewer && !view.batchRemoving && !view.scrollArrived(view.followTarget)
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
		DelegateChoice { roleValue: "math"; MathBlock {} }
		DelegateChoice { roleValue: "tool"; ToolBlock {} }
		DelegateChoice { roleValue: "error"; ErrorBlock {} }
		DelegateChoice { roleValue: "meta"; MetaBlock {} }
	}
}
