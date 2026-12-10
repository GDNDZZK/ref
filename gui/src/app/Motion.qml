// Adapted from an early version of LightBlueCube/qutie
pragma Singleton
import QtQuick
import RefGui

// Timing for every animation.
// Frequent interactions use a short exponential ease-out and never overshoot.
// Overshoot (emphasisEase) is reserved for rare moments such as switching themes.
QtObject {
	readonly property int quick: 120    // hover, press, focus
	readonly property int standard: 260 // enter, expand, collapse, reflow
	readonly property int slow: 480     // theme crossfade, turn divider, releasing held space
	readonly property int pulse: 1100   // period of the looping "working" pulse
	readonly property int calmPulse: 1800 // slower pulse for text, where a fast blink is distracting to read
	readonly property int copiedFeedbackMs: 1500 // how long a copy button shows that it copied

	readonly property int ease: Easing.OutExpo
	readonly property int emphasisEase: Easing.OutBack
	// Slow start, then away: an ease-out spends nearly all of its motion in the first
	// frames, so a short exit reads as a cut. Used where a glyph's exit should be seen.
	readonly property int exitEase: Easing.InCubic

	readonly property int dialogDrop: 16 // px a dialog drops into place
	readonly property real popScale: 0.97 // dialogs and menus grow from this
	readonly property real pressedScaleButton: 0.94 // text and dialog buttons while pressed
	readonly property real pressedScaleRow: 0.98 // list rows while pressed
	readonly property real tileEnterScale: 0.94
	readonly property real tileExitScale: 0.96
	readonly property int toastSlide: 24 // px a toast slides in from the right
	readonly property int toastInfoMs: 3500
	readonly property int toastWarnMs: 6000
	readonly property int toastErrorMs: 8000

	readonly property int interruptWindow: 1500 // ms in which a second Esc interrupts the session

	readonly property real enterDrop: 48 // px a new block drops into place while it fades in
	readonly property real exitDrop: 8 // px a block sinks while it fades out in a batch removal

	// Exponential chases track targets that keep moving: the scroll following the end
	// or a wheel target, a block's growing height. Each frame covers
	// 1 - e^(-frameTime / followLag) of the remaining distance, so a moving target
	// never restarts the motion and the speed does not depend on the frame rate.
	// Scroll chases round each step to whole pixels on top of this (ChatView.scrollStep).
	readonly property real followLag: 70
	readonly property real chaseSnap: 0.5 // px; closer than this counts as arrived

	function arrived(current, target) {
		return Math.abs(target - current) < chaseSnap
	}

	// One frame of a chase; frameTime in seconds, as FrameAnimation reports it.
	function chase(current, target, frameTime) {
		if (arrived(current, target))
			return target
		return current + (target - current) * (1 - Math.exp(-frameTime * Format.msPerSecond / followLag))
	}
}
