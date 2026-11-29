#!/usr/bin/env bash
set -e

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

setup_error() {
    printf '%s\n' "$@" 'See apps/mobile/README.md for Linux setup.' >&2
    exit 1
}

# Match the engines range in apps/mobile/package.json and resolve wrappers to
# the real executable for processes started by an existing Gradle daemon.
resolve_node() {
    node -e '
        const [major, minor] = process.versions.node.split(".").map(Number);
        const supported = (major === 22 && minor >= 13) || (major === 24 && minor >= 3) || major >= 26;
        if (!supported) process.exit(1);
        console.log(process.execPath);
    ' 2>/dev/null
}

if ! node_executable=$(resolve_node); then
    nvm_script="${NVM_DIR:-$HOME/.nvm}/nvm.sh"
    if [[ -r "$nvm_script" ]]; then
        . "$nvm_script" --no-use && nvm use --silent >/dev/null 2>&1 || true
    fi
    node_executable=$(resolve_node) || setup_error \
        'Android requires Node 22.13 or later in the 22.x series.' \
        'Run nvm install from the repository root or put a supported Node on PATH.'
fi

mobile_dir=apps/mobile
if [[ ! -d "$mobile_dir/node_modules/@react-native/gradle-plugin" ||
      ! -f "$mobile_dir/node_modules/@react-native-community/cli/build/bin.js" ||
      ! -f "$mobile_dir/node_modules/react-native/cli.js" ]]; then
    setup_error 'Android JavaScript dependencies are missing. Run npm ci --prefix apps/mobile with Node 22 active.'
fi

java_bin=${JAVA_HOME:+$JAVA_HOME/bin/}
if ! command -v "${java_bin}java" >/dev/null ||
   ! javac_version=$("${java_bin}javac" -version 2>/dev/null) ||
   ! [[ "$javac_version" =~ ^javac[[:space:]]+([0-9]+) ]] || (( BASH_REMATCH[1] < 17 )); then
    setup_error 'Android requires JDK 17 or newer. Set JAVA_HOME to the JDK directory or put its java and javac on PATH.'
fi

if ! command -v cargo >/dev/null || ! command -v rustc >/dev/null; then
    setup_error 'Android requires Rust. Install the Rust toolchain and put cargo and rustc on PATH.'
fi

if [[ -z "${ANDROID_HOME:-}" ]]; then
    ANDROID_HOME=${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}
    if [[ -z "${ANDROID_SDK_ROOT:-}" && ! -d "$ANDROID_HOME" && -d /tmp/zombiebox-android-tools/sdk ]]; then
        ANDROID_HOME=/tmp/zombiebox-android-tools/sdk
    fi
fi
if [[ ! -d "$ANDROID_HOME" ]]; then
    setup_error "Android SDK directory does not exist: $ANDROID_HOME" 'Set ANDROID_HOME to your Android SDK directory.'
fi
export ANDROID_HOME

missing_sdk_packages=()
require_sdk_file() {
    if [[ ! -f "$ANDROID_HOME/$1" ]]; then
        missing_sdk_packages+=("$2")
    fi
}
require_sdk_file platforms/android-37.0/android.jar 'platforms;android-37.0'
require_sdk_file build-tools/36.0.0/aapt2 'build-tools;36.0.0'
require_sdk_file build-tools/37.0.0/aapt2 'build-tools;37.0.0'
require_sdk_file cmake/3.22.1/bin/cmake 'cmake;3.22.1'
require_sdk_file ndk/27.1.12297006/source.properties 'ndk;27.1.12297006'
if (( ${#missing_sdk_packages[@]} )); then
    printf 'Install the missing packages in %s with sdkmanager:' "$ANDROID_HOME" >&2
    printf " '%s'" "${missing_sdk_packages[@]}" >&2
    printf '\n' >&2
    setup_error 'Set ANDROID_HOME if your SDK is installed elsewhere.'
fi

cd "$mobile_dir/android"
printf 'Building Android APK with %s (%s)\n' "$node_executable" "$("$node_executable" --version)"
exec ./gradlew "-PzombieboxNodeExecutable=$node_executable" :app:assembleRelease
