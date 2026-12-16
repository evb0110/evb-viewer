import { describe, expect, it } from 'vitest';
import { parseJavaMajorVersion, resolveJdk21Home } from '@scripts/android/gradle.mjs';

describe('scripts/android/gradle.mjs', () => {
    it('parses modern and legacy java -version outputs', () => {
        expect(parseJavaMajorVersion('openjdk version "21.0.5" 2024-10-15')).toBe(21);
        expect(parseJavaMajorVersion('java version "17.0.12" 2024-07-16 LTS')).toBe(17);
        expect(parseJavaMajorVersion('java version "1.8.0_402"')).toBe(8);
        expect(parseJavaMajorVersion('not a java version')).toBeNull();
    });

    it('keeps JAVA_HOME when it already points to JDK 21', () => {
        const home = resolveJdk21Home({
            env: { JAVA_HOME: '/custom/jdk21' },
            platform: 'darwin',
            probeMajor: (candidate) => (candidate === '/custom/jdk21' ? 21 : null),
            runDarwinJavaHome: () => '/should/not/be/used',
        });
        expect(home).toBe('/custom/jdk21');
    });

    it('falls back to darwin java_home and homebrew openjdk@21 when JAVA_HOME is not JDK 21', () => {
        const fromJavaHomeTool = resolveJdk21Home({
            env: { JAVA_HOME: '/custom/jdk17' },
            platform: 'darwin',
            probeMajor: (candidate) => {
                if (candidate === '/custom/jdk17') {
                    return 17;
                }
                if (candidate === '/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home') {
                    return 21;
                }
                return null;
            },
            runDarwinJavaHome: () => '/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home',
        });
        expect(fromJavaHomeTool).toBe('/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home');

        const homebrewPath = '/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home';
        const fromHomebrew = resolveJdk21Home({
            env: {},
            platform: 'darwin',
            probeMajor: (candidate) => (candidate === homebrewPath ? 21 : null),
            runDarwinJavaHome: () => null,
            pathExists: (candidate) => candidate === homebrewPath,
        });
        expect(fromHomebrew).toBe(homebrewPath);
    });

    it('resolves /usr/lib/jvm/java-21-* on linux', () => {
        const home = resolveJdk21Home({
            env: {},
            platform: 'linux',
            listLinuxJvmDirs: () => ['/usr/lib/jvm/java-21-openjdk-amd64'],
            probeMajor: (candidate) => (candidate === '/usr/lib/jvm/java-21-openjdk-amd64' ? 21 : null),
        });
        expect(home).toBe('/usr/lib/jvm/java-21-openjdk-amd64');
    });
});
