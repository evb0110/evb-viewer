import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

/**
 * Parses the Java major version from `java -version` output (typically written to stderr).
 * @param {string} output
 * @returns {number | null}
 */
export function parseJavaMajorVersion(output) {
    const match = /version\s+"(\d+)(?:\.(\d+))?/u.exec(output);
    if (!match) {
        return null;
    }
    const first = Number(match[1]);
    if (!Number.isInteger(first) || first <= 0) {
        return null;
    }
    if (first === 1 && match[2]) {
        const legacyMajor = Number(match[2]);
        return Number.isInteger(legacyMajor) ? legacyMajor : null;
    }
    return first;
}

/**
 * Returns the `java` binary path inside a JAVA_HOME directory.
 * @param {string} javaHome
 * @param {NodeJS.Platform} [platform]
 */
function javaExecutableForHome(javaHome, platform = process.platform) {
    return path.join(javaHome, 'bin', platform === 'win32' ? 'java.exe' : 'java');
}

/**
 * Probes `java -version` for a candidate `JAVA_HOME` and returns its major version, or null.
 * @param {string} javaHome
 * @param {{platform?: NodeJS.Platform}} [options]
 * @returns {number | null}
 */
export function probeJavaHomeMajorVersion(javaHome, { platform = process.platform } = {}) {
    const javaBin = javaExecutableForHome(javaHome, platform);
    if (!existsSync(javaBin)) {
        return null;
    }
    const result = spawnSync(javaBin, ['-version'], {
        encoding: 'utf8',
        stdio: 'pipe',
    });
    if (result.status !== 0) {
        return null;
    }
    return parseJavaMajorVersion(`${result.stderr ?? ''}\n${result.stdout ?? ''}`);
}

/**
 * Resolves a JDK 21 `JAVA_HOME`:
 * 1. Existing `env.JAVA_HOME` if its `java -version` reports major 21
 * 2. `/usr/libexec/java_home -v 21` on darwin
 * 3. `/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home` on darwin
 * 4. `/usr/lib/jvm/java-21-*` on linux
 * @param {{
 *   env?: NodeJS.ProcessEnv,
 *   platform?: NodeJS.Platform,
 *   probeMajor?: (javaHome: string) => number | null,
 *   runDarwinJavaHome?: () => string | null,
 *   listLinuxJvmDirs?: () => string[],
 *   pathExists?: (candidate: string) => boolean,
 * }} [options]
 * @returns {string | null}
 */
export function resolveJdk21Home({
    env = process.env,
    platform = process.platform,
    probeMajor = (javaHome) => probeJavaHomeMajorVersion(javaHome, { platform }),
    runDarwinJavaHome = () => {
        const result = spawnSync('/usr/libexec/java_home', ['-v', '21'], {
            encoding: 'utf8',
            stdio: 'pipe',
        });
        if (result.status !== 0) {
            return null;
        }
        const value = (result.stdout ?? '').trim();
        return value || null;
    },
    listLinuxJvmDirs = () => {
        const jvmRoot = '/usr/lib/jvm';
        if (!existsSync(jvmRoot)) {
            return [];
        }
        return readdirSync(jvmRoot)
            .filter((entry) => entry.startsWith('java-21-'))
            .sort()
            .map((entry) => path.join(jvmRoot, entry));
    },
    pathExists = existsSync,
} = {}) {
    const envJavaHome = env.JAVA_HOME?.trim();
    if (envJavaHome && probeMajor(envJavaHome) === 21) {
        return envJavaHome;
    }

    if (platform === 'darwin') {
        const macHome = runDarwinJavaHome();
        if (macHome && probeMajor(macHome) === 21) {
            return macHome;
        }
        const homebrewHome = '/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home';
        if (pathExists(homebrewHome) && probeMajor(homebrewHome) === 21) {
            return homebrewHome;
        }
    }

    if (platform === 'linux') {
        for (const candidate of listLinuxJvmDirs()) {
            if (probeMajor(candidate) === 21) {
                return candidate;
            }
        }
    }

    return null;
}

/**
 * Spawns `./android/gradlew` with `-p android` and forwarded args using resolved JDK 21.
 * @param {string[]} [gradleArgs]
 * @param {{env?: NodeJS.ProcessEnv, platform?: NodeJS.Platform, root?: string}} [options]
 */
export function runAndroidGradle(
    gradleArgs = process.argv.slice(2),
    { env = process.env, platform = process.platform, root = projectRoot } = {},
) {
    const javaHome = resolveJdk21Home({ env, platform });
    if (!javaHome) {
        throw new Error(
            'Could not locate JDK 21 for Android Gradle build. Install OpenJDK 21 (e.g. `brew install openjdk@21` on macOS) or set JAVA_HOME to a JDK 21 installation.',
        );
    }
    const gradlewPath = path.join(root, 'android', platform === 'win32' ? 'gradlew.bat' : 'gradlew');
    const pathSep = platform === 'win32' ? ';' : ':';
    const nextEnv = {
        ...env,
        JAVA_HOME: javaHome,
        PATH: `${path.join(javaHome, 'bin')}${pathSep}${env.PATH ?? ''}`,
    };
    const result = spawnSync(gradlewPath, ['-p', 'android', ...gradleArgs], {
        cwd: root,
        env: nextEnv,
        stdio: 'inherit',
    });
    if (result.error) {
        throw result.error;
    }
    return result.status ?? 1;
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    try {
        process.exit(runAndroidGradle());
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exit(1);
    }
}
