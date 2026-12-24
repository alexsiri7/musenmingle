# The phone apps (`mobile/`)

Muse & Mingle on Android and iPhone is the live website in a
[Capacitor](https://capacitorjs.com) shell: `mobile/capacitor.config.json`
points the app's WebView at `https://musenmingle.interstellarai.net`
(`server.url`), so every website change reaches the apps without an app
release. The spec is `openspec/specs/mobile-apps/spec.md`; its acceptance
tests are `tests/js/mobile_apps.test.js`.

## What the shell does

- **Full screen, no browser chrome**: the site fills a plain WebView. On
  iPhone it is inset below the status bar and notch (`ios.contentInset`:
  `automatic`), since the site doesn't lay itself out around them.
- **Back**: `@capacitor/app` makes the back button/gesture go back in the
  WebView's history (on the first page it does nothing; Home leaves the
  app). Nothing may add a `backButton` listener or a back callback (in
  `mobile/` or in the site's scripts). On iPhone, `ViewController.swift`
  turns on WebKit's edge swipe back (and forward) through that history.
- **Offline**: when the site can't be reached (no connection, DNS or TLS
  failure) the app shows `mobile/www/index.html` (`server.errorPath`), a
  self-contained branded page. HTTP errors (a 404, a form's 400) show the
  site's own page: on Android `MainActivity` stops Capacitor from sending
  those to the offline page too (iOS only does so for failed loads). On
  iPhone, Capacitor sends every failed load there, so `ViewController.swift`
  puts its own navigation delegate in front of Capacitor's and keeps loads
  that the app itself stopped (a newer tap, a file handed to Safari) away
  from it. It is the only file in the bundle (`webDir`); Capacitor serves just
  that page, so it inlines its CSS and icon and loads nothing.
- **Calendar files**: WebKit can't show the site's `.ics` files ("Add to
  calendar", "Download .ics"), so on iPhone the app opens them in Safari,
  which offers to add them to Calendar. "Subscribe" (`webcal://`) goes
  straight to Calendar.
- **Venue links leave the app**: Capacitor opens every host other than ours
  in the phone's browser. Keep `server.allowNavigation` unset (or our host
  only).
- **Location**: the Android manifest declares coarse and fine location,
  and the iOS `Info.plist` has the "when in use" usage string
  (`NSLocationWhenInUseUsageDescription`); each phone asks only when the
  site requests a position, i.e. when someone taps "Use my exact
  coordinates" on `/map`. Never background location.
- **Updates (Android)**: when Google Play has a newer version, `PlayUpdate`
  offers it on opening, downloads it while the app stays in use and then
  asks to restart. Only an app installed from Play is offered updates.
- **Privacy**: no npm packages beyond Capacitor's own (the tests reject
  anything else), and on Android only Google's Play update library
  (`com.google.android.play:app-update`), which asks the phone's Play Store
  app about updates. Saved and hidden events (the site's `localStorage`) are
  not copied to a backup: `android:allowBackup="false"` on Android, and on
  iPhone `ViewController.swift` excludes WebKit's data (`Library/WebKit`)
  from iCloud and computer backups. The iOS privacy manifest
  (`PrivacyInfo.xcprivacy`) declares no tracking and no collected data.
- **Icon and splash**: the site's mark (`src/icons/favicon.svg`): an
  adaptive-icon vector (`res/drawable/ic_launcher_foreground.xml`) and
  legacy PNGs in `res/mipmap-*` on Android; on iOS the 1024 px
  `AppIcon.appiconset` PNG and the `Splash.imageset` launch images, drawn
  from the same SVG geometry.

`mobile/android/` and `mobile/ios/` are the projects `npx cap add android`
and `npx cap add ios` generated, with those changes (iOS uses Swift Package
Manager, no CocoaPods). `npx cap sync` copies `www/` and the config into
them and rewrites the files marked "DO NOT MODIFY"/"DO NOT EDIT"; edit the
rest by hand.

## Building

Needs Node 22.12+, JDK 21 and the Android SDK (`ANDROID_HOME`):

```bash
cd mobile
npm ci
npx cap sync android
cd android && ./gradlew assembleDebug    # app/build/outputs/apk/debug/
```

`overrides` in `mobile/package.json` forces `plist` 5, because the latest
`@capacitor/cli`, `native-run` and `simple-plist` still ask for `plist` 3,
which has a high-severity advisory (GHSA-rwwr-mcmf-whxp). `plist` 5 is an
ES module that they load with `require`, hence Node 22.12 or later. It also
breaks `npx cap run ios` to a connected iPhone (`native-run` can't read the
phone's pairing record); run on a phone from Xcode instead. Drop the
override once all three packages ask for a fixed `plist`.

The iPhone app needs a Mac with Xcode 26+:

```bash
cd mobile
npm ci
npx cap sync ios
npx cap open ios                         # then run the App scheme
```

## Release builds in CI

### Android

`.github/workflows/android.yml` runs on changes under `mobile/` and by hand
(*Run workflow*). It builds `bundleRelease` with `versionCode` = the run
number and uploads the AAB as an artifact. Pull requests always build it
unsigned and never see the Doppler token; on `main` and manual runs a
missing token fails the job.

The upload key lives in Doppler. The workflow reads it with the repository
secret `DOPPLER_TOKEN`, a Doppler service token for the config holding:

| Doppler secret | Value |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | the upload keystore, `base64 -w0 upload.jks` |
| `ANDROID_KEYSTORE_PASSWORD` | the keystore's password |
| `ANDROID_KEY_ALIAS` | the key's alias |
| `ANDROID_KEY_PASSWORD` | the key's password |

Make the keystore once, keep it out of the repository, and enrol it as the
upload key in Google Play (Play App Signing):

```bash
keytool -genkeypair -keystore upload.jks -alias upload -keyalg RSA -keysize 4096 -validity 10000
```

#### Google Play internal testing

Every build of `main` is also released to Google Play's internal testing
track, where the testers chosen in Play Console can install it. This needs
`PLAY_SERVICE_ACCOUNT_JSON`, the JSON key of a Google Cloud service account,
either in the same Doppler config or as a repository secret (Doppler wins if
both are set). Without it the upload step is skipped and the job stays green.
Pull requests never see it, and manual runs from other branches don't upload.

To make the credential: enable the Google Play Android Developer API in a
Google Cloud project, create a service account there with a JSON key, then
invite its email address in Play Console (Users and permissions) with
permission to release this app to testing tracks.

If Play refuses an upload, the AAB is still in that run's artifacts. Two
refusals to expect while the app is new:

- **"Package not found"**: Google
  [documents](https://developers.google.com/android-publisher/edits) that
  its API only works on an app that already has one bundle uploaded through
  Play Console. Release the AAB to internal testing there by hand once.
- **Only draft releases are accepted**: users of the API report that Play
  says this for as long as Play Console lists the app as Draft, and that
  releasing to internal testing by hand doesn't change it. Finish the app's
  setup in Play Console so that it leaves Draft (they report that takes a
  release to closed testing or beyond); until then, release each AAB to
  internal testing by hand.

Once a run's AAB has reached Play, by hand or by upload, run the workflow
again rather than re-running that job: a re-run keeps its run number, and
Play refuses a `versionCode` it has seen.

### iPhone

`.github/workflows/ios.yml` runs on the same triggers on a macOS runner. It
archives the app with the build number = the run number and uploads the
IPA as an artifact. Pull requests always build it unsigned and never see
the signing credentials; on `main` and manual runs their absence fails the
job.

It reads the credentials from Doppler through the same `DOPPLER_TOKEN`
repository secret (its config then holds both platforms' secrets):

| Doppler secret | Value |
|---|---|
| `IOS_CERTIFICATE_BASE64` | the Apple Distribution certificate with its private key, `base64 -i distribution.p12` |
| `IOS_CERTIFICATE_PASSWORD` | the `.p12`'s export password |
| `IOS_PROVISIONING_PROFILE_BASE64` | an App Store provisioning profile for `net.interstellarai.musenmingle`, `base64 -i profile.mobileprovision` |

Both come from the Apple Developer account (Certificates, Identifiers &
Profiles): create the App ID `net.interstellarai.musenmingle`, an Apple
Distribution certificate (export it from Keychain Access as `.p12`), and an
App Store Connect provisioning profile for that App ID and certificate. The
workflow takes the team ID and profile name from the profile. Renew the
profile and certificate before they expire (yearly).

## Checks only a phone can make

Before a store release (#365), on both phones: the app opens from the home
screen with the icon; filters and saved events behave as on the website;
back from an event (the back gesture; on iPhone the swipe from the left
edge) returns to the same list and scroll position; in airplane mode the
app shows the offline page; "See it on …" opens the phone's browser
(Safari on iPhone); on iPhone "Add to calendar" on an event and
"Download .ics" on `/calendar` open Safari's add-to-Calendar sheet, not
the offline page; refusing location leaves everything but "Near me"
working; on Android, with an older build installed from Play, opening the
app offers the newer one and then asks to restart; on iPhone the page starts below the status bar, and a device
backup leaves `Library/WebKit` out (a failure to exclude it is logged
in the device console).
