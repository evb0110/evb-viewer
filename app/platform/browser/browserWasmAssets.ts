import assets from './browserWasmAssets.generated.json';

export function browserWasmPath(name: keyof typeof assets) {
    return assets[name].path;
}
