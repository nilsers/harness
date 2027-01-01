import XCTest
@testable import HarnessApp

final class ProtocolModelsTests: XCTestCase {
    func testDecodesApprovalRequestedEnvelope() throws {
        let json = """
        {
          "seq": 4,
          "ts_ms": 1735689600000,
          "event": {
            "type": "approval_requested",
            "request_id": "apr-1",
            "kind": { "Builtin": "bash" },
            "command": "git status",
            "timeout_secs": 120,
            "warning": null,
            "background": null
          }
        }
        """
        let env = try JSONDecoder().decode(ServerEnvelope.self, from: Data(json.utf8))
        XCTAssertEqual(env.seq, 4)
        guard case .approvalRequested(let approval) = env.event else {
            return XCTFail("Expected approvalRequested event")
        }
        XCTAssertEqual(approval.requestId, "apr-1")
        XCTAssertEqual(approval.kind.displayName, "bash")
        XCTAssertEqual(approval.command, "git status")
        XCTAssertEqual(approval.timeoutSecs, 120)
    }

    func testDecodesTranscriptItems() throws {
        let json = """
        [
          { "User": "hello" },
          { "Assistant": "hi there" },
          { "ToolDeclined": { "kind": { "Builtin": "bash" }, "command": "rm -rf /tmp/x" } }
        ]
        """
        let items = try JSONDecoder().decode([TranscriptItem].self, from: Data(json.utf8))
        XCTAssertEqual(items.count, 3)
        XCTAssertEqual(items[0], .user("hello"))
        XCTAssertEqual(items[1], .assistant("hi there"))
        XCTAssertEqual(items[2], .toolDeclined(kind: .builtin("bash"), command: "rm -rf /tmp/x"))
    }

    @MainActor
    func testChatViewModelReducesStreamingAndApprovalEvents() throws {
        let creds = ServerCredentials(baseURL: "https://mac.tailnet.ts.net", token: "tok", name: "Mac")
        let client = try HarnessClient(credentials: creds)
        let vm = ChatViewModel(sessionID: "s-1", client: client)

        vm.handle(envelope: ServerEnvelope(seq: 1, tsMs: 1, event: .assistantDelta("Hello ")))
        vm.handle(envelope: ServerEnvelope(seq: 2, tsMs: 2, event: .assistantDelta("world!")))
        XCTAssertEqual(vm.status, .streaming)
        XCTAssertEqual(vm.streamingContent, "Hello world!")

        vm.handle(envelope: ServerEnvelope(seq: 3, tsMs: 3, event: .assistantMessageDone))
        XCTAssertEqual(vm.streamingContent, "")
        XCTAssertEqual(vm.transcript, [.assistant("Hello world!")])

        let approval = PendingApproval(
            requestId: "apr-1",
            kind: .builtin("bash"),
            command: "echo hi",
            timeoutSecs: 60,
            warning: nil,
            background: nil
        )
        vm.handle(envelope: ServerEnvelope(seq: 4, tsMs: 4, event: .approvalRequested(approval)))
        XCTAssertEqual(vm.status, .awaitingApproval)
        XCTAssertEqual(vm.pendingApprovals, [approval])

        vm.handle(envelope: ServerEnvelope(seq: 5, tsMs: 5, event: .approvalResolved(requestId: "apr-1", decision: .approve)))
        XCTAssertTrue(vm.pendingApprovals.isEmpty)

        vm.handle(envelope: ServerEnvelope(seq: 6, tsMs: 6, event: .turnFinished))
        XCTAssertEqual(vm.status, .idle)
    }

    func testTuiMarkdownParserHandlesBlocks() {
        let md = """
        # Heading One
        Intro paragraph

        ```rust
        fn main() {}
        ```

        | ColA | ColB |
        | --- | --- |
        | 1 | 2 |

        > [!WARNING]
        > Careful here

        - [x] Done item
        - Plain bullet
        ---
        """
        let blocks = TuiMarkdownParser.parse(md)
        XCTAssertEqual(blocks.count, 8)
        XCTAssertEqual(blocks[0], .heading(level: 1, text: "Heading One"))
        XCTAssertEqual(blocks[1], .paragraph("Intro paragraph"))
        XCTAssertEqual(blocks[2], .codeBlock(lang: "rust", code: "fn main() {}"))
        XCTAssertEqual(blocks[3], .table(headers: ["ColA", "ColB"], rows: [["1", "2"]]))
        XCTAssertEqual(blocks[4], .callout(tone: .warning, lines: ["Careful here"]))
        XCTAssertEqual(blocks[5], .listItem(indent: 0, bullet: "☑", checked: true, text: "Done item"))
        XCTAssertEqual(blocks[6], .listItem(indent: 0, bullet: "•", checked: nil, text: "Plain bullet"))
        XCTAssertEqual(blocks[7], .horizontalRule)
    }
}
