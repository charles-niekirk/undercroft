package undercroft.client

/** One Server-Sent Event, as the stream sent it. */
data class SseEvent(
    /** The `event:` field; `message` when the event named none. */
    val event: String,
    /** The `data:` lines joined by newlines. */
    val data: String,
)

/**
 * Turns the lines of a Server-Sent Events stream into events, by the WHATWG rules the
 * API relies on: a blank line ends an event; lines that start with `:` are comments (the
 * API's keep-alives) and are dropped; an event with no `data:` line is dropped. `id:` and
 * `retry:` are ignored, since the API sets neither. An event the stream cuts off before
 * its blank line is never returned.
 */
class SseParser {
    private var event = ""
    private val data = mutableListOf<String>()

    /** Feeds one line, without its line ending. Returns the event it completes, if any. */
    fun line(line: String): SseEvent? {
        if (line.isEmpty()) {
            val out = if (data.isEmpty()) null else SseEvent(event.ifEmpty { "message" }, data.joinToString("\n"))
            event = ""
            data.clear()
            return out
        }
        if (line.startsWith(":")) return null
        val colon = line.indexOf(':')
        val field = if (colon == -1) line else line.substring(0, colon)
        val value = if (colon == -1) "" else line.substring(colon + 1).removePrefix(" ")
        when (field) {
            "event" -> event = value
            "data" -> data.add(value)
        }
        return null
    }
}
