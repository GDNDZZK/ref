import QtQuick
import RefGui

// Reusable smooth vertical scroller for Flickable / ListView: mouse wheel glide with
// rapid-notch boost, instant reversal, touchpad momentum coasting, and optional
// boundary pass-through for nested scroll containers.
SmoothWheelItem {
	id: scroller

	property Flickable target: null
	property bool propagateAtBounds: false
	property bool followMode: false
	property bool canEngageFollow: false

	allowTargetHorizontalWheel: target ? target.contentWidth > target.width + boundEpsilon : false
	readonly property real minContentY: target ? target.originY - target.topMargin : 0
	readonly property real maxContentY: target
		? Math.max(minContentY, target.originY + target.contentHeight + target.bottomMargin - target.height)
		: 0

	readonly property bool wheeling: motion.wheeling
	property real wheelRemaining: 0
	readonly property real wheelTarget: target
		? Math.max(minContentY, Math.min(maxContentY, target.contentY + wheelRemaining))
		: 0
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

	readonly property bool coasting: motion.coasting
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
	readonly property real boundEpsilon: 0.5
	readonly property real arrivalThreshold: 1.0
	readonly property real snapRemainingThreshold: 1.5
	readonly property bool active: motion.wheeling || motion.coasting || activityTimer.running
	readonly property bool userScrolling: motion.wheeling || motion.coasting || motion.touchScrolling

	signal userScrolled()
	signal followEngaged()
	signal followReleased()
	signal scrollActivity()
	signal boundaryOverscroll(int direction)

	x: 0
	y: 0
	z: 0
	width: target ? target.width : 0
	height: target ? target.height : 0

	QtObject {
		id: motion
		property bool wheeling: false
		property bool coasting: false
		property bool touchScrolling: false
	}

	function stackBehindContent() {
		if (target && scroller.parent === target && target.contentItem
				&& target.contentItem !== scroller && target.contentItem.parent === target)
			scroller.stackBeforeItem(target.contentItem)
	}

	function attachToTarget() {
		scroller.setWheelFilterTarget(target)
		if (!target)
			return
		if (scroller.parent !== target)
			scroller.parent = target
		stackBehindContent()
	}

	onParentChanged: stackBehindContent()
	onTargetChanged: {
		stop()
		attachToTarget()
	}
	onEnabledChanged: {
		if (!enabled)
			stop()
	}
	Component.onCompleted: attachToTarget()

	function markActivity() {
		activityTimer.restart()
		scrollActivity()
	}

	function stopWheel() {
		motion.wheeling = false
		wheelRemaining = 0
	}

	function stopCoast() {
		motion.coasting = false
		coastVelocity = 0
		coastRemainder = 0
	}

	function stop() {
		stopWheel()
		wheelBoost = 1.0
		lastWheelTime = 0
		lastWheelDirection = 0
		stopCoast()
		touchVelocity = 0
		pendingTouchDelta = 0
		lastTouchTime = 0
	}

	function resetTouchTracker() {
		touchVelocity = 0
		pendingTouchDelta = 0
		lastTouchTime = Date.now()
	}

	function shouldPropagate(deltaY) {
		if (!propagateAtBounds || !target)
			return false
		if (maxContentY <= minContentY + boundEpsilon)
			return true
		if (deltaY < 0 && target.contentY <= minContentY + boundEpsilon) {
			if (target.contentY > minContentY)
				target.contentY = minContentY
			return true
		}
		if (deltaY > 0 && target.contentY >= maxContentY - boundEpsilon && !followMode) {
			if (target.contentY < maxContentY)
				target.contentY = maxContentY
			return true
		}
		return false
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
		if (!target)
			return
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
		if (velocity < 0 && target.contentY <= minContentY)
			return
		if (velocity > 0 && (target.contentY >= maxContentY || followMode))
			return
		followReleased()
		stopWheel()
		coastVelocity = velocity
		coastRemainder = 0
		motion.coasting = true
		markActivity()
	}

	function coastStep(frameTime) {
		if (!target) {
			stopCoast()
			return
		}
		markActivity()
		const prevVelocity = coastVelocity
		const decay = Math.exp(-frameTime / coastDecay)
		coastVelocity = prevVelocity * decay
		const distance = prevVelocity * coastDecay * (1 - decay)
		const total = coastRemainder + distance
		const step = Math.trunc(total)
		coastRemainder = total - step
		if (step !== 0) {
			const next = Math.max(minContentY, Math.min(maxContentY, target.contentY + step))
			target.contentY = next
			if (next <= minContentY && coastVelocity < 0) {
				stopCoast()
				return
			}
			if (next >= maxContentY && coastVelocity > 0) {
				stopCoast()
				if (canEngageFollow)
					followEngaged()
				return
			}
		}
		if (Math.abs(coastVelocity) < coastStopVelocity) {
			stopCoast()
			if (prevVelocity > 0 && target.contentY >= maxContentY && canEngageFollow)
				followEngaged()
		}
	}

	function scrollBy(deltaY, glide) {
		if (!target)
			return
		markActivity()
		if (!glide) {
			scrollTo(target.contentY + deltaY, false)
			return
		}
		if (deltaY > 0 && (followMode || target.contentY >= maxContentY)) {
			stopWheel()
			if (canEngageFollow)
				followEngaged()
			else if (!followMode && target.contentY >= maxContentY)
				boundaryOverscroll(1)
			return
		}
		if (deltaY < 0 && target.contentY <= minContentY) {
			stopWheel()
			followReleased()
			boundaryOverscroll(-1)
			return
		}
		followReleased()
		const base = motion.wheeling && wheelRemaining * deltaY > 0 ? wheelRemaining : 0
		const desired = base + deltaY
		wheelRemaining = Math.max(minContentY - target.contentY, Math.min(maxContentY - target.contentY, desired))
		if (Math.abs(wheelRemaining) < arrivalThreshold) {
			stopWheel()
			if (deltaY < 0 && target.contentY + desired <= minContentY) {
				target.contentY = minContentY
				boundaryOverscroll(-1)
			} else if (deltaY > 0 && target.contentY + desired >= maxContentY) {
				target.contentY = maxContentY
				if (canEngageFollow)
					followEngaged()
				else if (!followMode)
					boundaryOverscroll(1)
			}
			return
		}
		motion.wheeling = true
		userScrolled()
	}

	function scrollTo(y, glide) {
		if (!target)
			return
		markActivity()
		if (glide) {
			scrollBy(y - target.contentY, true)
			return
		}
		stopWheel()
		const targetY = Math.max(minContentY, Math.min(maxContentY, y))
		if (y >= target.contentY && targetY >= maxContentY && canEngageFollow) {
			followEngaged()
			return
		}
		followReleased()
		target.contentY = targetY
		userScrolled()
	}

	function wheelStepFrame(frameTime) {
		if (!target) {
			stopWheel()
			return
		}
		markActivity()
		if (Math.abs(wheelRemaining) < arrivalThreshold) {
			if (wheelRemaining > 0 && target.contentY + wheelRemaining >= maxContentY - arrivalThreshold) {
				target.contentY = maxContentY
				if (canEngageFollow)
					followEngaged()
			}
			stopWheel()
			return
		}
		const sign = Math.sign(wheelRemaining)
		const decay = Math.exp(-frameTime * Format.msPerSecond / wheelLag)
		const rawStep = wheelRemaining * (1 - decay)
		let step = Math.abs(wheelRemaining) <= snapRemainingThreshold ? Math.round(wheelRemaining) : Math.round(rawStep)
		if (step === 0)
			step = sign
		if (Math.abs(step) > Math.abs(wheelRemaining))
			step = sign * Math.floor(Math.abs(wheelRemaining))
		const next = Math.max(minContentY, Math.min(maxContentY, target.contentY + step))
		wheelRemaining -= step
		target.contentY = next
		if (next <= minContentY && sign < 0) {
			stopWheel()
			return
		}
		if (next >= maxContentY && sign > 0) {
			stopWheel()
			if (canEngageFollow)
				followEngaged()
			return
		}
		if (Math.abs(wheelRemaining) < arrivalThreshold) {
			if (sign > 0 && (target.contentY > maxContentY - arrivalThreshold || target.contentY + wheelRemaining >= maxContentY - arrivalThreshold)) {
				target.contentY = maxContentY
				if (canEngageFollow)
					followEngaged()
			}
			stopWheel()
		}
	}

	function applyTouchDelta(event, sampleVelocity, resetMotion) {
		if (event.pixelDelta.y === 0)
			return true
		const deltaY = -event.pixelDelta.y
		if (shouldPropagate(deltaY)) {
			if (resetMotion) {
				stopCoast()
				stopWheel()
			}
			touchVelocity = 0
			pendingTouchDelta = 0
			event.accepted = false
			return false
		}
		if (resetMotion && motion.coasting)
			stopCoast()
		const prevY = target.contentY
		motion.touchScrolling = true
		try {
			scrollTo(target.contentY + deltaY, false)
		} finally {
			motion.touchScrolling = false
		}
		if (target.contentY === prevY) {
			if (deltaY < 0 && target.contentY <= minContentY + boundEpsilon) {
				followReleased()
				boundaryOverscroll(-1)
			} else if (deltaY > 0 && !followMode && !canEngageFollow && target.contentY >= maxContentY - boundEpsilon) {
				boundaryOverscroll(1)
			}
		}
		if (sampleVelocity)
			sampleTouchVelocity(deltaY, Date.now())
		return true
	}

	function handleTouchpadPhase(event) {
		switch (event.phase) {
		case Qt.ScrollBegin:
			if (event.pixelDelta.y === 0 && event.pixelDelta.x !== 0) {
				event.accepted = false
				return
			}
			if (propagateAtBounds && maxContentY <= minContentY + boundEpsilon) {
				event.accepted = false
				return
			}
			stopCoast()
			stopWheel()
			resetTouchTracker()
			applyTouchDelta(event, false, false)
			return
		case Qt.ScrollUpdate:
			if (event.pixelDelta.y === 0) {
				event.accepted = false
				return
			}
			applyTouchDelta(event, true, true)
			return
		case Qt.ScrollMomentum:
			if (event.pixelDelta.y === 0) {
				event.accepted = false
				return
			}
			stopCoast()
			touchVelocity = 0
			pendingTouchDelta = 0
			applyTouchDelta(event, false, false)
			return
		case Qt.ScrollEnd:
			if (event.pixelDelta.y === 0 && event.pixelDelta.x !== 0 && touchVelocity === 0 && pendingTouchDelta === 0) {
				event.accepted = false
				return
			}
			if (!applyTouchDelta(event, true, false))
				return
			startCoast()
			return
		}
	}

	function handleWheel(event) {
		if (!enabled || !target || !target.interactive) {
			event.accepted = false
			return
		}
		if (event.phase !== Qt.NoScrollPhase) {
			handleTouchpadPhase(event)
			return
		}
		if (event.angleDelta.y === 0) {
			event.accepted = false
			return
		}
		const dir = Math.sign(event.angleDelta.y)
		const now = Date.now()
		const sameDir = dir === lastWheelDirection && lastWheelTime > 0 && now - lastWheelTime <= wheelBoostWindowMs
		const nextBoost = sameDir
			? Math.min(wheelMaxBoost, wheelBoost + wheelBoostStep * Math.min(1, Math.abs(event.angleDelta.y) / wheelNotch))
			: 1.0
		const previewDeltaY = -event.angleDelta.y / wheelNotch * wheelStep * nextBoost
		if (shouldPropagate(previewDeltaY)) {
			stopWheel()
			stopCoast()
			wheelBoost = 1.0
			lastWheelTime = 0
			lastWheelDirection = 0
			event.accepted = false
			return
		}
		stopCoast()
		wheelBoost = nextBoost
		lastWheelTime = now
		const reversed = dir !== lastWheelDirection
		lastWheelDirection = dir
		if (reversed)
			wheelRemaining = 0
		scrollBy(previewDeltaY, true)
	}

	WheelHandler {
		target: null
		enabled: scroller.enabled
		blocking: !scroller.propagateAtBounds
		acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
		onWheel: event => {
			event.accepted = true
			scroller.handleWheel(event)
			const consume = scroller.propagateAtBounds && event.accepted
			scroller.setConsumeCurrentWheel(consume)
			const hasVerticalIntent = event.pixelDelta.y !== 0 || event.angleDelta.y !== 0
			scroller.setSkipTargetWheel(scroller.propagateAtBounds && !event.accepted && (hasVerticalIntent || !scroller.allowTargetHorizontalWheel))
		}
	}

	Timer {
		id: activityTimer
		interval: Motion.standard
	}

	FrameAnimation {
		running: scroller.wheeling
		onTriggered: scroller.wheelStepFrame(frameTime)
	}

	FrameAnimation {
		running: scroller.coasting
		onTriggered: scroller.coastStep(frameTime)
	}

	Connections {
		target: scroller.target
		function onMovementStarted() {
			scroller.stopWheel()
			scroller.stopCoast()
		}
	}
}
