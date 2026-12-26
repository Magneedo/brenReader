// The app on iOS: a view the core paints, and what the system tells it.

import IOSurface
import UIKit
import UniformTypeIdentifiers

@main
final class App: UIResponder, UIApplicationDelegate {
  func application(
    _ application: UIApplication, configurationForConnecting session: UISceneSession,
    options: UIScene.ConnectionOptions
  ) -> UISceneConfiguration {
    let configuration = UISceneConfiguration(name: nil, sessionRole: session.role)
    configuration.delegateClass = Scene.self
    return configuration
  }
}

final class Scene: UIResponder, UIWindowSceneDelegate {
  var window: UIWindow?

  func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options: UIScene.ConnectionOptions
  ) {
    guard let scene = scene as? UIWindowScene else { return }
    let folder = { (kind: FileManager.SearchPathDirectory) in
      FileManager.default.urls(for: kind, in: .userDomainMask)[0].path
    }
    let started = br_start(folder(.applicationSupportDirectory), folder(.cachesDirectory))
    let window = UIWindow(windowScene: scene)
    window.rootViewController = Screen()
    window.makeKeyAndVisible()
    self.window = window
    guard started else {
      let sorry = UIAlertController(
        title: nil, message: "brenReader cannot open its library.", preferredStyle: .alert)
      return Screen.main.present(sorry, animated: false)
    }
    receive(options.urlContexts.map(\.url))
  }

  func scene(_ scene: UIScene, openURLContexts contexts: Set<UIOpenURLContext>) {
    receive(contexts.map(\.url))
  }

  func sceneDidEnterBackground(_ scene: UIScene) {
    // Time to finish what is being written, and to send it. Who still has a
    // task when that is over is ended by the system.
    var task = UIBackgroundTaskIdentifier.invalid
    let end = {
      guard task != .invalid else { return }
      UIApplication.shared.endBackgroundTask(task)
      task = .invalid
    }
    task = UIApplication.shared.beginBackgroundTask(expirationHandler: end)
    br_close()
    Screen.main.canvas.rest()
    DispatchQueue.global().async {
      br_send()
      DispatchQueue.main.async(execute: end)
    }
  }

  func sceneWillEnterForeground(_ scene: UIScene) {
    br_news()
    Screen.main.canvas.wake()
  }
}

/// Copies files into the app's own folder, where they stay readable, and adds
/// them to the library.
func receive(_ urls: [URL]) {
  let files = FileManager.default
  let own = files.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
  // The system's own copies are not needed any more once they are taken in.
  let inbox = files.urls(for: .documentDirectory, in: .userDomainMask)[0]
    .appendingPathComponent("Inbox").resolvingSymlinksInPath().path
  var paths: [String] = []
  for url in urls where url.isFileURL {
    let scoped = url.startAccessingSecurityScopedResource()
    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
    let folder = own.appendingPathComponent("imported/\(UUID().uuidString)", isDirectory: true)
    let name = url.lastPathComponent.replacingOccurrences(of: "\n", with: " ")
    let copy = folder.appendingPathComponent(name)
    do {
      try files.createDirectory(at: folder, withIntermediateDirectories: true)
      try files.copyItem(at: url, to: copy)
      paths.append(copy.path)
      if url.deletingLastPathComponent().resolvingSymlinksInPath().path == inbox {
        try? files.removeItem(at: url)
      }
    } catch {
      try? files.removeItem(at: folder)
    }
  }
  guard !paths.isEmpty else { return }
  br_open(paths.joined(separator: "\n"))
  Screen.main.canvas.wake()
}

final class Screen: UIViewController, UIDocumentPickerDelegate {
  static private(set) var main: Screen!
  let canvas = Canvas()

  override func loadView() {
    Screen.main = self
    view = canvas
  }

  override var preferredStatusBarStyle: UIStatusBarStyle {
    br_light() ? .darkContent : .lightContent
  }

  func pick() {
    let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.item], asCopy: true)
    picker.allowsMultipleSelection = true
    picker.delegate = self
    present(picker, animated: true)
  }

  func documentPicker(_ picker: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
    receive(urls)
  }
}

final class Canvas: UIView, UITextFieldDelegate, UITextViewDelegate {
  /// Pictures of the screen, and the number of the frame each holds.
  private var surfaces: [(picture: IOSurface, frame: Int)] = []
  private var count = 0
  private var link: CADisplayLink!
  private var timer: Timer?
  private var light = false
  private var keyboard: CGFloat = 0
  private var field: (id: UInt64, view: UIView & UITextInput)?
  private var spots: [Spot] = []

  init() {
    super.init(frame: .zero)
    backgroundColor = UIColor(white: 0x22 / 255, alpha: 1)
    isMultipleTouchEnabled = true
    layer.contentsGravity = .topLeft
    link = CADisplayLink(target: self, selector: #selector(look))
    link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
    link.isPaused = true
    link.add(to: .main, forMode: .common)

    let edge = UIScreenEdgePanGestureRecognizer(target: self, action: #selector(goBack))
    edge.edges = .left
    addGestureRecognizer(edge)
    addGestureRecognizer(UIHoverGestureRecognizer(target: self, action: #selector(hover)))
    // Trackpads and mice only.
    let wheel = UIPanGestureRecognizer(target: self, action: #selector(scroll))
    wheel.allowedScrollTypesMask = .all
    let pinch = UIPinchGestureRecognizer(target: self, action: #selector(zoom))
    for gesture in [wheel, pinch] {
      gesture.allowedTouchTypes = []
      addGestureRecognizer(gesture)
    }

    let news = NotificationCenter.default
    news.addObserver(
      self, selector: #selector(moveKeyboard),
      name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
    news.addObserver(
      self, selector: #selector(listen),
      name: UIAccessibility.voiceOverStatusDidChangeNotification, object: nil)
    listen()
  }

  required init?(coder: NSCoder) { nil }

  // MARK: Painting

  private var scale: CGFloat { window?.screen.scale ?? 1 }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    layer.contentsScale = scale
    becomeFirstResponder()
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    resize()
    look()
  }

  override func safeAreaInsetsDidChange() {
    super.safeAreaInsetsDidChange()
    setNeedsLayout()
  }

  private func resize() {
    let i = safeAreaInsets
    let insets = [i.top, i.right, i.bottom, i.left].map(Float.init)
    let (width, height) = (bounds.width * scale, bounds.height * scale)
    br_resize(Int32(width.rounded()), Int32(height.rounded()), Float(scale), insets, Float(keyboard))
  }

  /// Something may have changed: looks again at the next frame.
  func wake() {
    link.isPaused = false
  }

  /// Gives back the memory only needed while things move.
  func rest() {
    surfaces.removeAll { $0.frame != count }
  }

  @objc private func look() {
    timer?.invalidate()
    let due = br_next()
    if due >= 0, due < 0.004 { br_tick() }
    if br_settle() { paint() }
    showField()
    if light != br_light() {
      light.toggle()
      Screen.main.setNeedsStatusBarAppearanceUpdate()
    }
    let next = br_next()
    link.isPaused = next < 0 || next > 0.02
    guard link.isPaused else { return }
    timer = Timer(timeInterval: next < 0 ? 2 : next, repeats: false) { [weak self] _ in
      next < 0 ? self?.rest() : self?.wake()
    }
    RunLoop.main.add(timer!, forMode: .common)
  }

  private func paint() {
    let (width, height) = (Int(bounds.width * scale), Int(bounds.height * scale))
    guard width > 0, height > 0 else { return }
    surfaces.removeAll { $0.picture.width != width || $0.picture.height != height }
    // One that is not on the screen, or a new one.
    let free = surfaces.firstIndex { $0.frame != count && !$0.picture.isInUse }
    let at = free ?? surfaces.count
    if free == nil {
      let bgra: UInt32 = 0x4247_5241
      guard
        let picture = IOSurface(properties: [
          .width: width, .height: height, .bytesPerElement: 4, .pixelFormat: bgra,
        ])
      else { return }
      surfaces.append((picture, 0))
    }
    let (picture, frame) = surfaces[at]
    picture.lock(options: [], seed: nil)
    let stride = picture.bytesPerRow / 4
    br_paint(
      picture.baseAddress.assumingMemoryBound(to: UInt32.self), stride, stride * height,
      frame == 0 ? 0 : count + 1 - frame)
    picture.unlock(options: [], seed: nil)
    count += 1
    surfaces[at].frame = count
    layer.contents = picture
    if UIAccessibility.isVoiceOverRunning { readAgain() }
  }

  // MARK: Fingers and pointers

  private func send(_ what: Int, _ finger: UInt64 = 0, _ at: CGPoint = .zero) {
    br_pointer(Int32(what), finger, Float(at.x), Float(at.y))
    wake()
  }

  private func each(_ touches: Set<UITouch>, _ what: Int) {
    for touch in touches {
      let finger = UInt64(UInt(bitPattern: Unmanaged.passUnretained(touch).toOpaque()))
      send(what, finger, touch.location(in: self))
    }
  }

  override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
    if event?.buttonMask.contains(.secondary) == true, let touch = touches.first {
      send(BR_MOVE, 0, touch.location(in: self))
      return send(BR_SECONDARY)
    }
    each(touches, BR_DOWN)
  }

  override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
    each(touches, BR_MOVE)
  }

  override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
    each(touches, BR_UP)
  }

  override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
    send(BR_CANCEL)
  }

  @objc private func goBack(_ gesture: UIScreenEdgePanGestureRecognizer) {
    guard gesture.state == .ended else { return }
    let far = gesture.translation(in: self).x > bounds.width / 3
    if far || gesture.velocity(in: self).x > 500 { key(0x1b) }
  }

  @objc private func hover(_ gesture: UIHoverGestureRecognizer) {
    let here = gesture.state == .began || gesture.state == .changed
    send(here ? BR_MOVE : BR_LEAVE, 0, gesture.location(in: self))
  }

  @objc private func scroll(_ gesture: UIPanGestureRecognizer) {
    if gesture.state == .began {
      send(BR_MOVE, 0, gesture.location(in: self))
    }
    send(BR_WHEEL, 0, gesture.translation(in: self))
    gesture.setTranslation(.zero, in: self)
    if gesture.state == .ended { send(BR_WHEEL_END) }
  }

  @objc private func zoom(_ gesture: UIPinchGestureRecognizer) {
    send(BR_ZOOM, 0, CGPoint(x: gesture.scale, y: 0))
    gesture.scale = 1
  }

  // MARK: Keys

  override var canBecomeFirstResponder: Bool { true }

  private func key(_ key: UInt32, _ text: String = "", _ flags: UIKeyModifierFlags = []) {
    br_key(
      key, text, flags.contains(.shift), flags.contains(.control), flags.contains(.alternate),
      flags.contains(.command))
    wake()
  }

  override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
    var others = presses
    for press in presses {
      guard let pressed = press.key else { continue }
      let named: UInt32? =
        switch pressed.keyCode {
        case .keyboardEscape: 0x1b
        case .keyboardReturnOrEnter, .keypadEnter: 0x0d
        case .keyboardTab: 0x09
        case .keyboardDeleteOrBackspace: 0x08
        case .keyboardDeleteForward: 0x7f
        case .keyboardUpArrow: 0xf700
        case .keyboardDownArrow: 0xf701
        case .keyboardLeftArrow: 0xf702
        case .keyboardRightArrow: 0xf703
        case .keyboardHome: 0xf729
        case .keyboardEnd: 0xf72b
        case .keyboardPageUp: 0xf72c
        case .keyboardPageDown: 0xf72d
        default: nil
        }
      // A text field gets the others itself.
      if field != nil, named != 0x1b { continue }
      let character = pressed.modifierFlags.intersection([.control, .command]).isEmpty
        ? pressed.characters : pressed.charactersIgnoringModifiers
      guard let code = named ?? character.unicodeScalars.first?.value else { continue }
      others.remove(press)
      key(code, named == nil ? character : "", pressed.modifierFlags)
    }
    if !others.isEmpty { super.pressesBegan(others, with: event) }
  }

  @objc private func moveKeyboard(_ news: Notification) {
    let end = news.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect ?? .zero
    let covered = bounds.intersection(convert(end, from: nil))
    // A small floating keyboard covers no edge.
    keyboard = covered.maxY >= bounds.maxY && covered.width >= bounds.width ? covered.height : 0
    resize()
    wake()
  }

  // MARK: Text fields

  /// Puts the system's own text field where the core wants one.
  private func showField() {
    guard let wanted = br_field_shown()?.pointee else {
      if let old = field?.view {
        field = nil
        old.removeFromSuperview()
        becomeFirstResponder()
      }
      return
    }
    if field?.id != wanted.id {
      field?.view.removeFromSuperview()
      let view: UIView & UITextInput = wanted.lines ? area() : line(wanted)
      field = (wanted.id, view)
      addSubview(view)
      setText(String(cString: wanted.text))
      view.becomeFirstResponder()
    }
    guard let view = field?.view else { return }
    if let line = view as? UITextField, line.isSecureTextEntry != wanted.secret {
      line.isSecureTextEntry = wanted.secret
    }
    view.frame = CGRect(
      x: CGFloat(wanted.x), y: CGFloat(wanted.y), width: CGFloat(wanted.width),
      height: CGFloat(wanted.height))
    let font = UIFont.systemFont(ofSize: CGFloat(wanted.size))
    (view as? UITextField)?.font = font
    (view as? UITextView)?.font = font
    let text = String(cString: wanted.text)
    if view.markedTextRange == nil, text != self.text { setText(text) }
  }

  private var text: String {
    let view = field?.view
    return (view as? UITextField)?.text ?? (view as? UITextView)?.text ?? ""
  }

  private func setText(_ text: String) {
    (field?.view as? UITextField)?.text = text
    (field?.view as? UITextView)?.text = text
  }

  private func line(_ wanted: br_field) -> UITextField {
    let view = UITextField()
    view.delegate = self
    view.textColor = Canvas.ink
    view.attributedPlaceholder = NSAttributedString(
      string: String(cString: wanted.hint),
      attributes: [.foregroundColor: UIColor(white: 0x88 / 255, alpha: 1)])
    view.isSecureTextEntry = wanted.secret
    view.keyboardType = wanted.address ? .URL : .default
    view.keyboardAppearance = .dark
    view.autocapitalizationType = .none
    view.autocorrectionType = .no
    view.returnKeyType = .done
    view.addTarget(self, action: #selector(changed), for: .editingChanged)
    return view
  }

  private func area() -> UITextView {
    let view = UITextView()
    view.delegate = self
    view.textColor = Canvas.ink
    view.backgroundColor = .clear
    view.keyboardAppearance = .dark
    view.textContainerInset = .zero
    view.textContainer.lineFragmentPadding = 0
    return view
  }

  private static let ink = UIColor(white: 0xee / 255, alpha: 1)

  @objc private func changed() {
    br_text(text)
    wake()
  }

  func textViewDidChange(_ view: UITextView) { changed() }

  func textFieldShouldReturn(_ view: UITextField) -> Bool {
    br_text(nil)
    wake()
    return false
  }

  // MARK: VoiceOver

  final class Spot: UIAccessibilityElement {
    var id: UInt64 = 0

    override func accessibilityActivate() -> Bool {
      guard id != 0 else { return false }
      br_activate(id)
      Screen.main.canvas.wake()
      return true
    }
  }

  @objc private func listen() {
    br_listen(UIAccessibility.isVoiceOverRunning)
    if link != nil { wake() }
  }

  /// Has VoiceOver look again when other things are on the screen.
  private func readAgain() {
    var found: [Spot] = []
    withUnsafeMutablePointer(to: &found) {
      br_elements($0) { to, id, x, y, width, height, text in
        let canvas = Screen.main.canvas
        let spot = Spot(accessibilityContainer: canvas)
        spot.id = id
        spot.accessibilityLabel = String(cString: text!)
        spot.accessibilityTraits = id == 0 ? .staticText : .button
        spot.accessibilityFrameInContainerSpace = CGRect(
          x: CGFloat(x), y: CGFloat(y), width: CGFloat(width), height: CGFloat(height))
        to!.assumingMemoryBound(to: [Spot].self).pointee.append(spot)
      }
    }
    let same = found.elementsEqual(spots) {
      $0.accessibilityLabel == $1.accessibilityLabel
        && $0.accessibilityFrameInContainerSpace == $1.accessibilityFrameInContainerSpace
    }
    if same { return }
    spots = found
    accessibilityElements = spots + [field?.view].compactMap { $0 }
    UIAccessibility.post(notification: .layoutChanged, argument: nil)
  }

  override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
    let page = bounds.height * 0.8
    let by: CGPoint
    switch direction {
    case .up, .previous: by = CGPoint(x: 0, y: page)
    case .down, .next: by = CGPoint(x: 0, y: -page)
    case .left:
      key(0xf703)
      return true
    default:
      key(0xf702)
      return true
    }
    send(BR_MOVE, 0, CGPoint(x: bounds.midX, y: bounds.midY))
    send(BR_WHEEL, 0, by)
    return true
  }

  override func accessibilityPerformEscape() -> Bool {
    key(0x1b)
    return true
  }
}
