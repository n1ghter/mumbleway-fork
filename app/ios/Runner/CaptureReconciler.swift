import Foundation

/// What the session should be, and what to do about the difference.
///
/// **This is the half of `AudioSession` that kept being wrong, extracted so it
/// can be run without CoreAudio.** Three defects shipped from the route-change
/// handler in four days: it re-applied a category change and so re-triggered
/// itself endlessly; it read a still-settling input count as a lost
/// microphone and re-activated, which a rider heard as the audio going on, off
/// and on again; and a bounded retry was added to the second, which turned an
/// endless loop into three audible ones.
///
/// Each time the fix was reasoned from the API and shipped unverified, because
/// the iOS simulator cannot run this app's audio at all — connecting aborts
/// inside `AURemoteIO`. What the simulator *can* do is run a pure function, so
/// the decision is now one: no session, no CoreAudio, no notifications.
///
/// # Commanded against observed, which is the whole lesson
///
/// `AVAudioSession` has two kinds of property and they must never be used the
/// same way:
///
/// - **Commanded** — `category`, `mode`, options. You set it, you read it back
///   from the same API, and it is true the instant the setter returns. A
///   legitimate basis for a decision.
/// - **Observed** — `inputNumberOfChannels`, `currentRoute`, `sampleRate`.
///   These describe a route that has *settled*, and immediately after
///   `setActive(true)` it has not. **Never a decision input.** Acting on one
///   mid-settle is the on-off-on, and bounding how often you do it is a damper
///   on an oscillator rather than a fix.
///
/// `isInputAvailable` is the question actually worth asking — is there any
/// input hardware on this route — and it answers straight away. A zero count
/// with input available means "not yet", which is a third state and the one
/// the old code did not have: it had only *right* and *wrong*, so during the
/// settling window it was forced to guess, and guessed wrong roughly as often
/// as the window was open. That is why it only ever appeared without a
/// headset, where no SCO negotiation covers the gap.
enum CaptureReconciler {

  /// iOS owns the devices from `.began` through the asynchronous answer to
  /// "does the app still want audio?" at `.ended`. A second interruption can
  /// arrive while that answer is in flight.
  struct Interruption {
    enum Resume: Equatable {
      case stale
      case inactive
      case activate
    }

    private(set) var blocksReconfiguration = false
    private var revision: UInt64 = 0

    mutating func begin() {
      revision &+= 1
      blocksReconfiguration = true
    }

    mutating func requestResume() -> UInt64 {
      revision &+= 1
      blocksReconfiguration = true
      return revision
    }

    func isCurrent(_ token: UInt64) -> Bool { token == revision }

    mutating func finishResume(_ token: UInt64, wantedActive: Bool, appWantsAudio: Bool) -> Resume {
      guard isCurrent(token) else { return .stale }
      blocksReconfiguration = false
      return wantedActive && appWantsAudio ? .activate : .inactive
    }
  }

  /// What this app has asked for. `active` is the one leg that cannot be read
  /// back — `AVAudioSession` exposes no `isActive` — so it is a belief, held
  /// by one writer, and the diagnostics panel labels it as such.
  struct Desired: Equatable {
    var active: Bool
    var capturing: Bool

    init(active: Bool, capturing: Bool) {
      self.active = active
      self.capturing = capturing
    }
  }

  /// One look at the live session.
  struct Reading: Equatable {
    /// `AVAudioSession.Category.rawValue`. Commanded, so safe to compare.
    var category: String
    /// `AVAudioSession.CategoryOptions.rawValue`. Also commanded.
    ///
    /// **This is what tells the two states apart now.** Both listen and
    /// capture in `.playAndRecord` — the listening state gained a microphone
    /// so the tap gesture could be *heard* rather than felt — so the category
    /// alone no longer distinguishes them. What differs is whether
    /// hands-free Bluetooth is offered, which is exactly the thing that
    /// decides whether a rider's music stays at full bandwidth.
    var options: UInt
    /// Observed. Only ever used to tell *settled* from *settling*.
    var inputChannels: Int
    /// Answered immediately, unlike the count.
    var inputAvailable: Bool
    /// Whether the input this app has **asked for** is the hands-free one.
    ///
    /// `AVAudioSession.preferredInput`, not `currentRoute`. Commanded, so it
    /// is true the instant the setter returns and it obeys this file's own
    /// rule about which properties may decide. The observed route is still
    /// settling right after `setActive(true)`, and deciding on it is the fault
    /// this type was created to stop.
    ///
    /// **Without this the reconciler had no fixed point while capturing.** It
    /// answered `.preferHandsFreeInput` on every route change, and
    /// `setPreferredInput` on a live session posts a route change of its own —
    /// so the handler drove itself round for the whole call, interrupting the
    /// input each time. Measured on a helmet recording: two thirds of it was
    /// bit-exact zero, in bursts, with the audio arriving in runs of about
    /// 270 ms separated by gaps of about 120 ms. The rider reported it as
    /// taps on the helmet not registering, which is true and is the smaller
    /// half of it — two thirds of their speech was going nowhere too.
    ///
    /// It never happened on the phone's own microphone, which is what made it
    /// look like a tap-detection problem rather than a session one:
    /// `preferHandsFreeInput()` guards on finding a `.bluetoothHFP` port, so
    /// with no headset it returns early and the loop has no body.
    var preferredIsHandsFree: Bool

    init(
      category: String,
      options: UInt,
      inputChannels: Int,
      inputAvailable: Bool,
      preferredIsHandsFree: Bool = false
    ) {
      self.category = category
      self.options = options
      self.inputChannels = inputChannels
      self.inputAvailable = inputAvailable
      self.preferredIsHandsFree = preferredIsHandsFree
    }
  }

  static let playback = "AVAudioSessionCategoryPlayback"
  static let playAndRecord = "AVAudioSessionCategoryPlayAndRecord"

  /// The category this app wants for a given intent.
  ///
  /// The same one either way now. See `Reading.options`.
  static func category(forCapturing _: Bool) -> String {
    playAndRecord
  }

  /// Whether a set of category options offers hands-free Bluetooth.
  ///
  /// The one bit that separates the states: with it, a headset goes to the
  /// hands-free profile and everything the rider hears drops to telephone
  /// bandwidth; without it, output stays on A2DP and the microphone is the
  /// phone's own, which is all the gesture needs.
  static func offersHandsFree(_ options: UInt) -> Bool {
    options & allowBluetoothHFP != 0
  }

  /// `AVAudioSession.CategoryOptions.allowBluetooth`, which is the hands-free
  /// one despite the name. Spelled as a number because this type is pure and
  /// deliberately does not import AVFoundation.
  static let allowBluetoothHFP: UInt = 0x4

  enum Action: Equatable {
    /// Already as asked. **The route change this app caused lands here**, which
    /// is what stops the handler reacting to itself.
    case none
    /// Set the category — the only commanded change there is.
    case setCategory(capturing: Bool)
    /// Settled on an input; make sure it is the helmet's and not the phone's.
    case preferHandsFreeInput
    /// Desired and actual differ only because the route has not settled. **Do
    /// nothing**: a settled route posts its own notification, and acting now
    /// is the fault this type exists to prevent.
    case waitForRouteToSettle
    /// There is genuinely no input hardware on this route. Re-activating
    /// cannot conjure one, so say so instead of trying again.
    case reportNoInput
  }

  /// How to give the microphone back.
  enum Release: Equatable {
    /// Change the category and nothing else. The session stays active, so the
    /// engine's output stream is never interrupted.
    case categoryOnly
    /// Put the session down with `.notifyOthersOnDeactivation` and bring it
    /// straight back up as `.playback`.
    case deactivateAndReactivate
  }

  /// **Only tear the session down when there is a profile to hand back.**
  ///
  /// `stopCapture` deactivated the session every time, on the strength of a
  /// guess the specification admits to: `.notifyOthersOnDeactivation` is "what
  /// lets a headset fall back off the hands-free profile", and that is on a
  /// *full* deactivation, so the session was put down and brought back up in
  /// case a category change alone was not enough.
  ///
  /// On a route with no Bluetooth in it that buys nothing and costs
  /// everything: deactivating stops the audio unit, interrupts the output
  /// stream the engine has open on it, and posts interruption and route-change
  /// notifications — on every tap-to-stop. A rider testing on the phone's own
  /// speaker gets all of the cost and none of the reason.
  ///
  /// So the expensive path is kept for exactly the case it was written for and
  /// nowhere else. Whether even that case needs it is still unmeasured, and
  /// still noted as such in `docs/CAPTURE_ON_DEMAND.md`.
  static func release(routeHasBluetooth: Bool) -> Release {
    routeHasBluetooth ? .deactivateAndReactivate : .categoryOnly
  }

  /// One step. Pure, total, and a fixed point once it answers `.none`.
  static func next(desired: Desired, reading: Reading) -> Action {
    guard desired.active else { return .none }

    if reading.category != category(forCapturing: desired.capturing)
      || offersHandsFree(reading.options) != desired.capturing
    {
      return .setCategory(capturing: desired.capturing)
    }

    guard desired.capturing else { return .none }

    // Asked for already, so asking again would only interrupt the input and
    // post the notification that brought us here. This is the fixed point.
    if reading.inputChannels > 0 {
      return reading.preferredIsHandsFree ? .none : .preferHandsFreeInput
    }
    if reading.inputAvailable { return .waitForRouteToSettle }
    return .reportNoInput
  }
}
