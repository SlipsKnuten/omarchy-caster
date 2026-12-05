import QtQuick
import QtTest
import "../Model.js" as Model

TestCase {
  name: "CasterModel"

  // QtTest has no exception assertion; this is the usual stand-in.
  function verifyException(callback) {
    var thrown = false
    try { callback() } catch (exception) { thrown = true }
    verify(thrown, "expected an exception")
  }

  function test_envelope() {
    compare(Model.envelope('{"api":1,"ok":true,"result":{"state":"idle"}}').state, "idle")
    verifyException(function() { Model.envelope('{"api":2,"ok":true,"result":{}}') })
    verifyException(function() {
      Model.envelope('{"api":1,"ok":false,"error":{"code":"test","message":"failed"}}')
    })
  }

  function test_sourceFiltering() {
    var rows = [
      { id: "window:1", kind: "window" },
      { id: "screen:1", kind: "screen" }
    ]
    compare(Model.byKind(rows, "window").length, 1)
    compare(Model.firstId(rows, "screen:1"), "screen:1")
    compare(Model.firstId(rows, "missing"), "window:1")
  }

  function test_workspaceLabel() {
    compare(Model.workspaceLabel("3"), "Workspace 3")
    compare(Model.workspaceLabel("special:scratchpad"), "Scratchpad")
    compare(Model.workspaceLabel("special:magic"), "Scratchpad")
    compare(Model.workspaceLabel("special:notes"), "Scratchpad · notes")
    compare(Model.workspaceLabel("music"), "music")
    compare(Model.workspaceLabel(""), "")
    compare(Model.workspaceLabel(undefined), "")
  }

  function test_failedCastLeavesPanelReady() {
    compare(Model.stageLabel("error"), "Ready to cast")
    verify(!Model.isActive("error"))
  }

  function test_problemTime() {
    var now = new Date(2026, 11, 5, 15, 0)
    var at = function(day, hour, minute) {
      return new Date(2026, 11, day, hour, minute).getTime() / 1000
    }
    compare(Model.problemTime(at(5, 14, 24), now), "14:24")
    compare(Model.problemTime(at(4, 9, 5), now), "Yesterday 09:05")
    compare(Model.problemTime(at(3, 23, 59), now), "3 Dec 23:59")
  }

  function test_problemsLabel() {
    compare(Model.problemsLabel(0), "Problems")
    compare(Model.problemsLabel(3), "Problems (3)")
  }

  function test_screenNumber() {
    compare(Model.screenNumber(0, 1), "")
    compare(Model.screenNumber(0, 2), "Screen 1")
    compare(Model.screenNumber(1, 2), "Screen 2")
  }

  function test_activeStates() {
    verify(Model.isActive("connecting"))
    verify(Model.isActive("negotiating"))
    verify(Model.isActive("streaming"))
    verify(Model.isActive("stopping"))
    verify(!Model.isActive("idle"))
    verify(!Model.isActive("error"))
  }

  function test_optionsAreStable() {
    compare(Model.qualityOptions().map(function(row) { return row.value }).join(","),
            "auto,720p,1080p")
    compare(Model.bitrateOptions().map(function(row) { return row.value }).join(","),
            "auto,4,6,8")
  }
}
