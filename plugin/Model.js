function envelope(text) {
  var value = JSON.parse(String(text || ""))
  if (value.api !== 1) throw new Error("Caster controller API mismatch")
  if (!value.ok) {
    var error = value.error || {}
    throw new Error(error.message || String(error) || "Caster command failed")
  }
  return value.result
}

function byKind(sources, kind) {
  return (sources || []).filter(function(source) { return source.kind === kind })
}

function findById(rows, id) {
  for (var i = 0; i < (rows || []).length; i++) {
    if (rows[i].id === id) return rows[i]
  }
  return null
}

function firstId(rows, preferred) {
  if (findById(rows, preferred)) return preferred
  return rows && rows.length > 0 ? rows[0].id : ""
}

function isActive(state) {
  return state === "connecting" || state === "negotiating"
      || state === "streaming" || state === "stopping"
}

function stageLabel(state) {
  switch (state) {
  case "connecting": return "Connecting"
  case "negotiating": return "Negotiating"
  case "streaming": return "Casting"
  case "stopping": return "Stopping"
  // A failed cast is reported by notification and in Problems; the panel
  // itself is ready for the next cast.
  case "error": return "Ready to cast"
  default: return "Ready to cast"
  }
}

// Hyprland workspace name -> where the user will find the window.
function workspaceLabel(name) {
  var value = String(name || "")
  if (value === "") return ""
  if (value.indexOf("special:") === 0) {
    var rest = value.slice("special:".length)
    return rest === "" || rest === "scratchpad" || rest === "special" || rest === "magic"
        ? "Scratchpad"
        : "Scratchpad · " + rest
  }
  return /^-?[0-9]+$/.test(value) ? "Workspace " + value : value
}

function pad(value) {
  return value < 10 ? "0" + value : String(value)
}

// When a problem happened, relative to `now` (both Date objects):
// "14:24", "Yesterday 14:24" or "3 Dec 14:24".
function problemTime(seconds, now) {
  var when = new Date(Number(seconds || 0) * 1000)
  var clock = pad(when.getHours()) + ":" + pad(when.getMinutes())
  var startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate())
  var dayMs = 24 * 60 * 60 * 1000
  if (when >= startOfToday) return clock
  if (when >= new Date(startOfToday.getTime() - dayMs)) return "Yesterday " + clock
  var months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
  return when.getDate() + " " + months[when.getMonth()] + " " + clock
}

function problemsLabel(count) {
  return count > 0 ? "Problems (" + count + ")" : "Problems"
}

// "Screen 2" when there is more than one screen to tell apart; sources
// arrive in Hyprland's monitor order.
function screenNumber(index, count) {
  return count > 1 ? "Screen " + (index + 1) : ""
}

function sourceDescription(kind) {
  return kind === "window"
    ? "Only the selected application window is visible on the TV."
    : "The full output is visible, including notifications and other windows."
}

function qualityOptions() {
  return [
    { value: "auto", label: "Auto (recommended)" },
    { value: "720p", label: "720p · 30 fps" },
    { value: "1080p", label: "1080p · 30 fps" }
  ]
}

function bitrateOptions() {
  return [
    { value: "auto", label: "Auto" },
    { value: "4", label: "4 Mbps" },
    { value: "6", label: "6 Mbps" },
    { value: "8", label: "8 Mbps" }
  ]
}
