pragma Singleton
import QtQuick

// The tools that talk to other sessions, with the icon each shows (see SessionBody and ToolBody).
QtObject {
	readonly property var icons: ({
		"send_message": "chat-send",
		"create_session": "chat-plus",
		"resume_session": "chat-plus",
		"list_sessions": "chat-list",
		"message_status": "chat-send",
		"close_session": "chat-x",
		"read_session": "chat"
	})

	function isSessionTool(toolName) {
		return Fields.has(icons, toolName)
	}

	// The icon of a session tool; the chat icon for any other name.
	function iconOf(toolName) {
		return isSessionTool(toolName) ? icons[toolName] : "chat"
	}
	function extractTarget(toolName, inputObject, output, meta) {
		const input = inputObject ?? ({})
		const out = typeof output === "string" ? output : ""
		const metaObj = meta ?? ({})

		let sessionId = Fields.stringOf(metaObj, "session_id").trim()
		let messageId = Fields.stringOf(metaObj, "message_id").trim()
		let sessionName = ""

		if (toolName === "message_status" && out !== "") {
			const statusMatch = out.match(/\bMessage\s+[^\s"]+\s+to\s+"([^"]+)"/)
			if (statusMatch && statusMatch[1])
				sessionName = statusMatch[1].trim()
		}

		if (sessionId === "" && out !== "") {
			const patterns = [
				/Delivered to "[^"]*" \((ses_[^)\s]+)\)/,
				/Created session "[^"]*" \(id (ses_[^)\s]+)\)/,
				/Resumed session "[^"]*" \(id (ses_[^)\s]+)\)/,
				/Session "[^"]*" \(id (ses_[^)\s]+)\)/,
				/Closed session "[^"]*" \((ses_[^)\s]+)\)/
			]
			for (let i = 0; i < patterns.length; ++i) {
				const m = out.match(patterns[i])
				if (m && m[1]) {
					sessionId = m[1].trim()
					break
				}
			}
		}

		if (messageId === "" && out !== "") {
			const msgMatch = out.match(/\b[Mm]essage id ([A-Za-z0-9_-]+)/)
			if (msgMatch && msgMatch[1])
				messageId = msgMatch[1].trim()
		}

		let sessionQuery = ""
		if (toolName !== "create_session") {
			const queryKeys = ["to", "name", "session"]
			for (let i = 0; i < queryKeys.length; ++i) {
				const v = Fields.stringOf(input, queryKeys[i]).trim()
				if (v !== "") {
					sessionQuery = v
					break
				}
			}
			if (sessionQuery === "" && toolName === "message_status")
				sessionQuery = sessionName
		}

		if (messageId === "")
			messageId = Fields.stringOf(input, "message_id").trim()

		return {
			sessionId: sessionId,
			sessionName: sessionName,
			sessionQuery: sessionQuery,
			messageId: messageId,
			fallbackFirstMessage: toolName === "create_session" && messageId === ""
		}
	}

	function resolveSessionId(knownSessions, idOrName) {
		if (typeof idOrName !== "string")
			return ""
		const key = idOrName.trim()
		if (key === "")
			return ""
		const known = knownSessions ?? ({})
		const ids = known.ids
		if (ids && Fields.has(ids, key) && ids[key] === true)
			return key
		const names = known.names
		if (names && Fields.has(names, key) && typeof names[key] === "string" && names[key] !== "")
			return names[key]
		return ""
	}

	function displayLabel(knownSessions, idOrName, fallback) {
		const known = knownSessions ?? ({})
		const labels = known.labels
		const resolvedId = resolveSessionId(known, idOrName)
		if (resolvedId !== "" && labels && Fields.has(labels, resolvedId)) {
			const label = labels[resolvedId]
			if (typeof label === "string" && label.trim() !== "")
				return label
		}
		if (typeof fallback === "string" && fallback.trim() !== "")
			return fallback
		if (typeof idOrName === "string" && idOrName.trim() !== "")
			return idOrName.trim()
		return resolvedId
	}

	function isSessionDetailTool(toolName) {
		return toolName === "send_message"
			|| toolName === "create_session"
			|| toolName === "read_session"
			|| toolName === "close_session"
			|| toolName === "resume_session"
			|| toolName === "context_window"
	}

	function detailFor(toolName, inputObject, output, meta, knownSessions, fallbackDetail) {
		if (!isSessionDetailTool(toolName))
			return fallbackDetail
		const input = inputObject ?? ({})
		const targetInfo = extractTarget(toolName, input, output, meta)
		let rawTarget = targetInfo.sessionId !== "" ? targetInfo.sessionId : targetInfo.sessionQuery
		if (toolName === "send_message") {
			const to = Fields.stringOf(input, "to")
			if (to === "" && rawTarget === "")
				return fallbackDetail
			const label = displayLabel(knownSessions, rawTarget, to)
			return label !== "" ? ("\u2192 " + label) : fallbackDetail
		}
		if (toolName === "create_session") {
			if (rawTarget === "")
				return fallbackDetail
			const label = displayLabel(knownSessions, rawTarget, Fields.stringOf(input, "name"))
			if (label === "")
				return fallbackDetail
			return label + " (" + Fields.stringOf(input, "agent") + ")"
		}
		const sessionArg = Fields.stringOf(input, "session")
		if (rawTarget === "")
			rawTarget = sessionArg.trim()
		if (sessionArg === "" && rawTarget === "")
			return fallbackDetail
		const label = displayLabel(knownSessions, rawTarget, sessionArg)
		return label !== "" ? label : fallbackDetail
	}
}
