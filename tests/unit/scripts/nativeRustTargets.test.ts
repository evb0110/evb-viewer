import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

interface INativeRustTarget {
    arch: string;
    binaryExtension: string;
    cargoTargetArgs: string[];
    isHostTarget: boolean;
    platform: string;
    platformArch: string;
    rustTarget: string;
}

interface INativeRustTargetsModule {
    getRequestedNativeRustTarget: (
        env?: Record<string, string | undefined>,
        hostTarget?: {
            arch: string;
            platform: string;
        },
    ) => INativeRustTarget;
}

const { getRequestedNativeRustTarget } = (await import(
    pathToFileURL(path.join(process.cwd(), 'scripts/native-rust-targets.mjs')).href
)) as INativeRustTargetsModule;

describe('native Rust targets', () => {
    it('names the host target too, so an ambient Cargo default target cannot redirect the build', () => {
        expect(
            getRequestedNativeRustTarget(
                {},
                {
                    arch: 'arm64',
                    platform: 'darwin',
                },
            ),
        ).toEqual({
            arch: 'arm64',
            binaryExtension: '',
            cargoTargetArgs: ['--target', 'aarch64-apple-darwin'],
            isHostTarget: true,
            platform: 'darwin',
            platformArch: 'darwin-arm64',
            rustTarget: 'aarch64-apple-darwin',
        });
    });

    it('resolves Windows arm64 as a cargo cross target on Windows x64 release runners', () => {
        expect(
            getRequestedNativeRustTarget(
                {
                    EVB_NATIVE_TARGET_ARCH: 'arm64',
                    EVB_NATIVE_TARGET_PLATFORM: 'win',
                },
                {
                    arch: 'x64',
                    platform: 'win32',
                },
            ),
        ).toEqual({
            arch: 'arm64',
            binaryExtension: '.exe',
            cargoTargetArgs: ['--target', 'aarch64-pc-windows-msvc'],
            isHostTarget: false,
            platform: 'win32',
            platformArch: 'win32-arm64',
            rustTarget: 'aarch64-pc-windows-msvc',
        });
    });

    it('normalizes platform and architecture aliases across macOS, Linux, and Windows targets and rejects unknown values', () => {
        expect(
            getRequestedNativeRustTarget(
                { EVB_NATIVE_TARGET_ARCH: 'amd64', EVB_NATIVE_TARGET_PLATFORM: 'macos' },
                { arch: 'arm64', platform: 'darwin' },
            ),
        ).toEqual({
            arch: 'x64',
            binaryExtension: '',
            cargoTargetArgs: ['--target', 'x86_64-apple-darwin'],
            isHostTarget: false,
            platform: 'darwin',
            platformArch: 'darwin-x64',
            rustTarget: 'x86_64-apple-darwin',
        });
        expect(
            getRequestedNativeRustTarget(
                { EVB_NATIVE_TARGET_ARCH: 'aarch64', EVB_NATIVE_TARGET_PLATFORM: 'linux' },
                { arch: 'x64', platform: 'linux' },
            ),
        ).toEqual({
            arch: 'arm64',
            binaryExtension: '',
            cargoTargetArgs: ['--target', 'aarch64-unknown-linux-gnu'],
            isHostTarget: false,
            platform: 'linux',
            platformArch: 'linux-arm64',
            rustTarget: 'aarch64-unknown-linux-gnu',
        });
        expect(
            getRequestedNativeRustTarget(
                { EVB_NATIVE_TARGET_ARCH: 'x86_64', EVB_NATIVE_TARGET_PLATFORM: 'linux' },
                { arch: 'x64', platform: 'linux' },
            ),
        ).toEqual({
            arch: 'x64',
            binaryExtension: '',
            cargoTargetArgs: ['--target', 'x86_64-unknown-linux-gnu'],
            isHostTarget: true,
            platform: 'linux',
            platformArch: 'linux-x64',
            rustTarget: 'x86_64-unknown-linux-gnu',
        });
        expect(() => getRequestedNativeRustTarget({ EVB_NATIVE_TARGET_PLATFORM: 'freebsd' }, { arch: 'x64', platform: 'linux' })).toThrow(
            /Unsupported native Rust target platform/u,
        );
        expect(() => getRequestedNativeRustTarget({ EVB_NATIVE_TARGET_ARCH: 'riscv64' }, { arch: 'x64', platform: 'linux' })).toThrow(
            /Unsupported native Rust target architecture/u,
        );
    });
});
