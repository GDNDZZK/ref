import QtQuick
import RefGui

// Numeric configuration field (integer or decimal) where clearing the input yields `undefined`
// so optional keys in `ref.json` can be omitted cleanly.
FocusScope {
	id: numField

	// `undefined` / `null` when unset, else a number.
	property var value: undefined
	property real minimum: -Infinity
	property real maximum: Infinity
	property bool exclusiveMinimum: false
	property real step: 1
	property bool decimals: false
	property string suffix: ""
	property string placeholderText: ""
	property string errorText: ""
	property string inputText: ""
	property bool outOfRange: false
	property bool invalidSyntax: false

	signal valueModified(var newValue)

	readonly property bool hasValue: typeof value === "number" && Number.isFinite(value)
	readonly property string rangeErrorText: {
		if (!outOfRange)
			return ""
		if (exclusiveMinimum && maximum === Infinity)
			return qsTr("Must be greater than %1").arg(formatBound(minimum))
		if (!exclusiveMinimum && maximum === Infinity)
			return qsTr("Must be at least %1").arg(formatBound(minimum))
		if (exclusiveMinimum)
			return qsTr("Must be greater than %1 and at most %2").arg(formatBound(minimum)).arg(formatBound(maximum))
		return qsTr("Must be between %1 and %2").arg(formatBound(minimum)).arg(formatBound(maximum))
	}
	readonly property string syntaxErrorText: invalidSyntax
		? (decimals ? qsTr("Enter a valid number") : qsTr("Enter a whole number"))
		: ""
	readonly property string effectiveError: errorText !== ""
		? errorText
		: (syntaxErrorText !== "" ? syntaxErrorText : rangeErrorText)
	readonly property bool hasError: effectiveError !== ""
	readonly property bool hasValidationError: hasError
	readonly property bool hasUncommittedEdit: inputText.trim() !== formatValue(value)

	function formatBound(bound) {
		if (bound === -Infinity)
			return "-∞"
		if (bound === Infinity)
			return "∞"
		return String(bound)
	}

	function formatValue(val) {
		if (typeof val !== "number" || !Number.isFinite(val))
			return ""
		return String(val)
	}

	// Compare decimal coefficients, not two already-rounded JS numbers.
	function canonical(text) {
		const parts = text.toLowerCase().split("e")
		const mantissa = parts[0].replace(/^-/, "")
		const point = mantissa.indexOf(".")
		const digits = mantissa.replace(".", "").replace(/^0+/, "")
		if (digits === "")
			return "0"
		const coefficient = digits.replace(/0+$/, "")
		const scale = (point < 0 ? 0 : mantissa.length - point - 1) - Number(parts[1] ?? "0")
		return (text.startsWith("-") ? "-" : "") + coefficient + "e" + (digits.length - coefficient.length - scale)
	}

	function isOutOfBounds(parsed) {
		const belowMin = exclusiveMinimum ? (parsed <= minimum) : (parsed < minimum)
		return belowMin || parsed > maximum
	}

	function syncFromValue() {
		const formatted = formatValue(value)
		if (input.text !== formatted)
			input.text = formatted
		inputText = formatted
		invalidSyntax = false
		outOfRange = false
	}

	function resetState() {
		syncFromValue()
	}

	function parseAndEmit(normalizeText) {
		inputText = input.text
		const raw = input.text.trim()
		if (raw === "") {
			invalidSyntax = false
			outOfRange = false
			if (normalizeText && input.text !== "")
				input.text = ""
			inputText = input.text
			if (value !== undefined) {
				value = undefined
				valueModified(undefined)
			}
			return
		}
		const pattern = decimals ? /^-?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/ : /^-?\d+$/
		if (!pattern.test(raw)) {
			invalidSyntax = true
			outOfRange = false
			return
		}
		const exact = canonical(raw)
		const parsed = Number(raw)
		if (!Number.isFinite(parsed) || Math.abs(parsed) > 9007199254740991 || canonical(String(parsed)) !== exact) {
			invalidSyntax = true
			outOfRange = false
			return
		}
		if (isOutOfBounds(parsed)) {
			invalidSyntax = false
			outOfRange = true
			return
		}
		invalidSyntax = false
		outOfRange = false
		if (normalizeText) {
			const formatted = formatValue(parsed)
			if (input.text !== formatted)
				input.text = formatted
			inputText = formatted
		}
		if (value !== parsed) {
			value = parsed
			valueModified(parsed)
		}
	}

	function stepBy(direction) {
		if (!enabled || invalidSyntax || outOfRange)
			return
		const minAllowed = exclusiveMinimum
			? (Number.isFinite(minimum) ? minimum + step : -Infinity)
			: minimum
		const base = hasValue ? value : (Number.isFinite(minAllowed) && minAllowed > 0 ? minAllowed : 0)
		// Add integer coefficients at a common scale. Reject steps which
		// cannot be represented exactly instead of rounding the existing value.
		const a = canonical(String(base)).split("e")
		const b = canonical(String(step)).split("e")
		const ae = Number(a[1] ?? 0)
		const be = Number(b[1] ?? 0)
		const exp = Math.min(ae, be, 0)
		const left = Number(a[0]) * Math.pow(10, ae - exp)
		const right = Number(b[0]) * Math.pow(10, be - exp)
		const sum = left + direction * right
		const exact = String(sum) + "e" + exp
		const result = Number(exact)
		if (![left, right, sum].every(n => Number.isSafeInteger(n)) || !Number.isFinite(result)
				|| canonical(String(result)) !== canonical(exact)) {
			invalidSyntax = true
			return
		}
		input.text = String(Math.min(maximum, Math.max(minAllowed, result)))
		parseAndEmit(true)
	}

	implicitWidth: 180
	implicitHeight: Theme.fieldHeight + (hasError ? errorLabel.implicitHeight + 6 : 0)
	opacity: enabled ? 1 : Theme.disabledOpacity

	onValueChanged: {
		if (!input.activeFocus)
			syncFromValue()
	}
	Component.onCompleted: syncFromValue()

	Rectangle {
		id: box
		width: parent.width
		height: Theme.fieldHeight
		radius: Theme.radius
		color: Theme.background
		border.color: numField.hasError ? Theme.dangerText : (input.activeFocus ? Theme.accentText : Theme.border)

		Behavior on border.color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

		TextInput {
			id: input
			anchors {
				left: parent.left
				leftMargin: 12
				right: trailing.left
				rightMargin: 8
				top: parent.top
				bottom: parent.bottom
			}
			verticalAlignment: TextInput.AlignVCenter
			color: Theme.text
			selectionColor: Theme.selection
			selectedTextColor: Theme.text
			font { family: Theme.monoFamily; pixelSize: Theme.codeFontSize }
			clip: true
			focus: true
			Accessible.name: numField.placeholderText
			onTextEdited: numField.parseAndEmit(false)
			onEditingFinished: {
				if (text !== numField.formatValue(numField.value) || numField.hasError)
					numField.parseAndEmit(true)
			}
			Keys.onUpPressed: event => {
				numField.stepBy(1)
				event.accepted = true
			}
			Keys.onDownPressed: event => {
				numField.stepBy(-1)
				event.accepted = true
			}

			PlaceholderText {
				anchors.fill: parent
				textInput: input
				text: numField.placeholderText
				font.pixelSize: Theme.secondaryFontSize
				elide: Text.ElideRight
			}
		}

		Row {
			id: trailing
			anchors { right: parent.right; rightMargin: 6; verticalCenter: parent.verticalCenter }
			spacing: 4

			Text {
				textFormat: Text.PlainText
				visible: numField.suffix !== ""
				anchors.verticalCenter: parent.verticalCenter
				text: numField.suffix
				color: Theme.textMuted
				font.pixelSize: Theme.smallFontSize
			}

			Column {
				anchors.verticalCenter: parent.verticalCenter
				spacing: 0

				Item {
					width: 20
					height: 14

					Chevron {
						anchors.centerIn: parent
						implicitWidth: 10
						implicitHeight: 10
						rotation: -90
						color: upHover.hovered ? Theme.text : Theme.textMuted
					}
					HoverHandler { id: upHover; enabled: numField.enabled; cursorShape: Qt.PointingHandCursor }
					TapHandler { enabled: numField.enabled; onTapped: numField.stepBy(1) }
				}

				Item {
					width: 20
					height: 14

					Chevron {
						anchors.centerIn: parent
						implicitWidth: 10
						implicitHeight: 10
						rotation: 90
						color: downHover.hovered ? Theme.text : Theme.textMuted
					}
					HoverHandler { id: downHover; enabled: numField.enabled; cursorShape: Qt.PointingHandCursor }
					TapHandler { enabled: numField.enabled; onTapped: numField.stepBy(-1) }
				}
			}
		}
	}

	Text {
		id: errorLabel
		textFormat: Text.PlainText
		visible: numField.hasError
		anchors { top: box.bottom; topMargin: 6; left: parent.left; right: parent.right }
		text: numField.effectiveError
		color: Theme.dangerText
		font.pixelSize: Theme.smallFontSize
		wrapMode: Text.Wrap
	}
}
