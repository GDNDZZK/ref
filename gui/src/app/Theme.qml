// Adapted from an early version of LightBlueCube/qutie
pragma Singleton
import QtQuick
import RefGui

// Colors, type and layout metrics. `dark` follows the system color scheme; Main.qml
// binds it to the user's choice.
QtObject {
	property bool dark: Application.styleHints.colorScheme === Qt.Dark

	readonly property color background: dark ? "#16171a" : "#fafaf9"
	readonly property color surface: dark ? "#1f2024" : "#f1f1ef"
	readonly property color surfaceHover: dark ? "#292a2f" : "#e7e7e4"
	readonly property color border: dark ? "#2d2f35" : "#c8c8c4"
	readonly property color text: dark ? "#e6e6e9" : "#1d1d1f"
	readonly property color textMuted: dark ? "#8e909a" : "#6b6d75"
	readonly property color accent: dark ? "#7aa2f7" : "#94caef"
	readonly property color onAccent: dark ? "#10131a" : "#ffffff"
	readonly property color success: dark ? "#6cc28a" : "#2e9d5b"
	readonly property color danger: dark ? "#ec6f73" : "#d23f45"
	readonly property color selection: dark ? "#2f4a7a" : "#c9dafc"
	readonly property color userBubble: dark ? "#222a3a" : "#e9effc"
	readonly property color userBubbleBorder: dark ? "#2e3a52" : "#d5e1f8"
	readonly property color codeBackground: dark ? "#1b1c20" : "#f4f4f2"
	readonly property color errorSurface: dark ? "#2a1d20" : "#fcefef"
	readonly property color errorBorder: dark ? "#5c2f35" : "#f0c3c5"
	readonly property color scrollHandle: dark ? "#4a4d56" : "#c6c6c2"
	readonly property color scrollHandlePressed: dark ? "#6b6e79" : "#9fa1a8"
	// Attention that is not an error: permission, delay, retry, an interrupted turn.
	readonly property color warning: dark ? "#e6b450" : "#b7791f"
	readonly property color warningSurface: dark ? "#2b2417" : "#fcf4e2"
	readonly property color warningBorder: dark ? "#5a4723" : "#ecd29a"
	readonly property color idleDot: dark ? "#808e909a" : "#806b6d75" // textMuted at half opacity: a session or server with nothing going on
	// Tone colours for text and icons (4.5:1 / 3:1 on background and surface). Fills, dots and bars stay on the tones above.
	readonly property color accentText: dark ? "#7aa2f7" : "#356889"
	readonly property color successText: dark ? "#6cc28a" : "#00723a"
	readonly property color dangerText: dark ? "#ec6f73" : "#ba2632"
	readonly property color warningText: dark ? "#e6b450" : "#8c5802"
	readonly property color infoText: dark ? "#6fb7e0" : "#04689d"
	readonly property color scrim: dark ? "#8c000000" : "#40000000" // behind dialogs
	// Messages from other sessions, diff hunks, tool input.
	readonly property color info: dark ? "#6fb7e0" : "#2a7fb5"
	readonly property color diffAdded: dark ? "#6cc28a" : "#1f7a4d"
	readonly property color diffAddedBackground: dark ? "#1d2f27" : "#e3f3e9"
	readonly property color diffRemoved: dark ? "#ec6f73" : "#b3303f"
	readonly property color diffRemovedBackground: dark ? "#33202a" : "#fbe6e8"
	readonly property color matchBackground: dark ? "#3a3420" : "#fff1c2" // grep matches
	readonly property real disabledOpacity: 0.4 // a control that cannot be used now
	readonly property real staleOpacity: 0.55 // messages before the last compaction
	// Composer in shell mode (`!command`): amber, like the TUI's warning color.
	readonly property color shellSurface: dark ? "#2a2419" : "#fbf3e3"
	readonly property color shellBorder: dark ? "#f5a742" : "#d9922b"

	// Agent colors, named as in the TUI's configuration (primary, secondary, ...).
	readonly property color agentOrange: dark ? "#fab283" : "#d4783a"
	readonly property color agentBlue: dark ? "#5c9cf5" : "#2f6fd6"
	readonly property color agentPurple: dark ? "#9d7cd8" : "#7a52c2"
	readonly property color agentRed: dark ? "#e06c75" : "#d23f45"
	readonly property color agentYellow: dark ? "#f5a742" : "#c98312"
	readonly property color agentGreen: dark ? "#7fd88f" : "#2e9d5b"
	readonly property color agentCyan: dark ? "#56b6c2" : "#2a8f9c"
	readonly property var agentPalette: [agentBlue, agentPurple, agentGreen, agentOrange, agentRed, agentCyan, agentYellow] // for agents without a color, by position

	readonly property string syntaxTheme: dark ? "Breeze Dark" : "Breeze Light" // KSyntaxHighlighting theme names

	readonly property string monoFamily: SystemFonts.fixed.family
	readonly property int fontSize: 15
	readonly property int smallFontSize: 12
	readonly property int codeFontSize: 13
	// Sizes next to fontSize for text one step below it; written out because the web generator reads literals.
	readonly property int secondaryFontSize: 14 // fontSize - 1
	readonly property int compactFontSize: 13 // fontSize - 2
	readonly property int captionFontSize: 13 // smallFontSize + 1
	readonly property int microFontSize: 11

	readonly property int radiusSmall: 6
	readonly property int radius: 10
	readonly property int radiusLarge: 18

	readonly property int toolBodyPaddingX: 14
	readonly property int toolBodyPaddingY: 10
	readonly property int toolBodyBottomExtra: 2 // the body has this much more below than above
	readonly property int pagePadding: 24
	readonly property int composerBottomMargin: 12
	readonly property int metaLineHeight: 20 // a line of the meta row under a message
	readonly property int metaGap: 4 // space between a message's last block and its meta row
	readonly property int metaAfterGap: 2 // space below a meta row (~4 px internal bottom space -> ~6 px visual)
	readonly property int sessionMessageAfterGap: 6 // space below a peer/spawn card (no trailing meta row -> ~6 px visual)
	readonly property int reasoningGap: 6 // space below a reasoning block (~2.5 px glyph descent -> ~8.5 px visual, centered against gap above)
	readonly property int blockSpacing: 14
	readonly property int turnGap: 6 // space below the divider that opens a turn (matches meta/session gap above)
	readonly property int contentWidth: 760 // reading column

	// Window shell: sidebar, command palette, dialogs, split view, toasts, banner.
	readonly property int windowMinWidth: 640
	readonly property int windowMinHeight: 420
	readonly property int sidebarWidth: 264
	readonly property int sidebarMinWidth: 210
	readonly property int sidebarMaxWidth: 480
	readonly property int sidebarPadding: 8
	readonly property int sidebarHeaderHeight: 52
	readonly property int sidebarRowHeight: 56
	readonly property int sidebarHistoryRowHeight: 44
	readonly property int sidebarSectionHeight: 28
	readonly property int listLabelInset: 18 // of a section label in the sidebar and in pick lists
	readonly property int sidebarFooterHeight: 44
	readonly property int sidebarMinRunningRows: 3
	readonly property int sidebarMinHistoryRows: 3
	readonly property int buttonHeight: 34
	readonly property int fieldHeight: 38
	readonly property int pickRowHeight: 44
	readonly property int emptyStateHeight: 64
	readonly property int paletteWidth: 560
	readonly property int paletteSearchHeight: 52
	readonly property int paletteRowHeight: 40
	readonly property int paletteMaxRows: 9
	readonly property real paletteTopRatio: 0.14
	readonly property int dialogWidth: 480
	readonly property int dialogWidthWide: 640
	readonly property int settingsWidth: 520
	readonly property int configDialogWidth: 860
	readonly property int statusDotSize: 8 // the dot of a session, server or activity
	readonly property int windowButtonMargin: 14 // distance of the corner buttons from the window edge
	readonly property int windowButtonGap: 8 // between corner buttons
	readonly property int overlayEdgeMargin: 24 // least distance of the palette and dialogs from the window edge
	readonly property int dialogPadding: 22 // inset of dialog content from the dialog edge
	readonly property int dialogHeaderHeight: 56
	readonly property int dialogFooterHeight: 64
	readonly property real dialogMaxHeightRatio: 0.8
	readonly property int tileMinWidth: 420
	readonly property int tileMinHeight: 300
	readonly property int tileGap: 12
	readonly property int tilePadding: 16
	readonly property int tileHeaderHeight: 36
	readonly property int toastWidth: 320
	readonly property int toastMax: 4
	readonly property int bannerHeight: 40

	// The color of an agent: `spec` is its configured color (#rrggbb, #rgb or a name), `index` its position
	// in the agent list, which picks the palette entry when there is no usable spec.
	function agentColor(spec, index) {
		const named = {
			primary: agentOrange, orange: agentOrange,
			secondary: agentBlue, blue: agentBlue,
			accent: agentPurple, purple: agentPurple,
			error: agentRed, red: agentRed,
			warning: agentYellow, yellow: agentYellow,
			success: agentGreen, green: agentGreen,
			info: agentCyan, cyan: agentCyan
		}
		const key = spec.trim().toLowerCase()
		if (named[key] !== undefined)
			return named[key]
		if (/^#([0-9a-f]{3}|[0-9a-f]{6})$/.test(key))
			return key
		return index < 0 ? textMuted : agentPalette[index % agentPalette.length]
	}

	// Deterministic palette position from an arbitrary id (root session, agent name).
	function hashIndex(key) {
		const multiplier = 31
		const modulus = 1000003
		let hash = 0
		for (let i = 0; i < key.length; ++i)
			hash = (hash * multiplier + key.charCodeAt(i)) % modulus
		return hash
	}

	// Deterministic palette color from an arbitrary id (root session, agent name).
	function hashColor(key) {
		return agentColor("", hashIndex(key))
	}

	// The color of the agent called `name`, as the agent picker and the composer show it: by its
	// place in `agents`. An agent that is not listed (deleted, or not saved yet) falls back to its
	// name's hash. `spec` replaces the configured color, e.g. an edit that is not saved yet.
	function agentColorByName(agents, name, spec) {
		const position = agents ? agents.findIndex(agent => agent.name === name) : -1
		const configured = spec ?? (position < 0 ? "" : (agents[position].color ?? ""))
		return agentColor(configured, position < 0 ? hashIndex(name) : position)
	}
}
