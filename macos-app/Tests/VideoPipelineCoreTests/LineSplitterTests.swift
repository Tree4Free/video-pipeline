import XCTest

@testable import VideoPipelineCore

final class LineSplitterTests: XCTestCase {
    func testPartialChunksAreJoined() {
        var splitter = LineSplitter()
        XCTAssertEqual(splitter.append(Data("ab".utf8)), [])
        XCTAssertEqual(splitter.append(Data("c\nd".utf8)), ["abc"])
        XCTAssertEqual(splitter.flush(), ["d"])
        XCTAssertEqual(splitter.flush(), [])
    }

    func testCRLFAndMultipleLinesInOneChunk() {
        var splitter = LineSplitter()
        XCTAssertEqual(splitter.append(Data("a\r\nb\n\nc\n".utf8)), ["a", "b", "", "c"])
    }

    func testOverLongLineIsCut() {
        var splitter = LineSplitter(maxLineBytes: 8)
        let lines = splitter.append(Data(String(repeating: "a", count: 20).utf8))
        XCTAssertEqual(lines, ["aaaaaaaa", "aaaaaaaa"])
        XCTAssertEqual(splitter.flush(), ["aaaa"])
    }

    func testMultiByteCharacterSplitAcrossChunks() {
        var splitter = LineSplitter()
        let bytes = Array("é\n".utf8)
        XCTAssertEqual(splitter.append(Data(bytes[0..<1])), [])
        XCTAssertEqual(splitter.append(Data(bytes[1...])), ["é"])
    }
}
