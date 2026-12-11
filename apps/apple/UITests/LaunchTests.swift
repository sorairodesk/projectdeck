import XCTest

/// 見本のデータ（`-usesSample YES`）で起動し、下のタブが出て切り替えられることを確かめる。
/// iPhone のシミュレータで流す（Mac の実行先では流さない）。
final class LaunchTests: XCTestCase {
    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    func testLaunchWithSampleData() throws {
        let app = XCUIApplication()
        app.launchArguments += ["-usesSample", "YES"]
        app.launch()

        let tabs = app.tabBars.firstMatch
        XCTAssertTrue(tabs.waitForExistence(timeout: 15), "下のタブが出ない")

        // タブが6つあるので、iPhone では後ろのタブが「その他」にまとまる。前の2つだけ確かめる。
        for name in ["Deck", "Agent"] {
            let button = tabs.buttons[name]
            XCTAssertTrue(button.waitForExistence(timeout: 5), "\(name) のタブがない")
            button.tap()
        }
    }
}
