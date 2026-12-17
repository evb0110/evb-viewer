import { describe, expect, it } from 'vitest';
import { redactLogText } from '@contracts/redactLogText';

describe('redactLogText', () => {
    it('redacts URL credentials, every query value, and fragments without hiding routing diagnostics', () => {
        const input =
            'GET https://alice:secret@updates.example.test:8443/releases/v1/latest.yml?channel=stable&token=s3cr3t&channel=beta&flag#private-section failed';

        expect(redactLogText(input)).toBe(
            'GET https://[redacted]@updates.example.test:8443/releases/v1/latest.yml?channel=[redacted]&token=[redacted]&channel=[redacted]&flag=[redacted]#[redacted] failed',
        );
    });

    it('hides whole quoted paths, spaces and JSON-escaped separators included', () => {
        const cases: Array<[string, string]> = [
            ['/Users/alice/report.pdf.backups/medical-record.pdf', '/Users/[redacted]'],
            ['browser://documents/abc/input.pdf, fallback=ocr.pdf', 'browser://documents/abc/[redacted], fallback=ocr.pdf'],
            [
                'failed to read "C:\\Users\\alice\\" EACCES while reading document.pdf',
                'failed to read "C:\\Users\\[redacted]" EACCES while reading document.pdf',
            ],
            [JSON.stringify({ path: '/Users/example/My Documents/scan 1677.pdf' }), '{"path":"/Users/[redacted]"}'],
            [JSON.stringify({ path: 'C:\\Users\\example\\My Docs\\scan.pdf' }), '{"path":"C:\\\\Users\\\\[redacted]"}'],
            [JSON.stringify({ ref: 'browser://documents/abc123/My Thesis Draft.pdf' }), '{"ref":"browser://documents/abc123/[redacted]"}'],
            [JSON.stringify({ url: 'file:///Users/example/My Docs/a.pdf' }), '{"url":"file://[redacted]"}'],
        ];
        for (const [input, expected] of cases) {
            expect(redactLogText(input)).toBe(expected);
            expect(redactLogText(expected)).toBe(expected);
        }
    });

    it('redacts valid apostrophes and balanced parentheses inside URL secrets', () => {
        const input = "Request (https://us'er:pa)ss@host.test/a(b)?token=a'b)c) failed";

        expect(redactLogText(input)).toBe('Request (https://[redacted]@host.test/a(b)?token=[redacted]) failed');
    });

    it('redacts percent-encoded userinfo and query values', () => {
        expect(redactLogText('https://user%40example.test:pa%3Ass@host.test/path?redirect=https%3A%2F%2Fprivate.test%2F')).toBe(
            'https://[redacted]@host.test/path?redirect=[redacted]',
        );
    });

    it('redacts composite JSON secret values without damaging sibling diagnostics', () => {
        expect(redactLogText('event={"authorization":{"scheme":"Basic","credentials":"abc def"},"next":"useful"}')).toBe(
            'event={"authorization":"[redacted-secret]","next":"useful"}',
        );
    });

    it('redacts password and key field names without matching longer words', () => {
        const redacted = redactLogText(
            'password=one passwd=two pwd=three secret=four client_secret=five private-key=six passwordless=visible secretary=visible',
        );

        expect(redacted.match(/\[redacted-secret\]/gu)).toHaveLength(6);
        expect(redacted).toContain('passwordless=visible');
        expect(redacted).toContain('secretary=visible');
        for (const value of ['one', 'two', 'three', 'four', 'five', 'six']) {
            expect(redacted).not.toContain(`=${value}`);
        }
    });

    it('preserves the existing header, bearer, data, file, and home-path redaction', () => {
        const input = [
            'authorization: super-secret',
            'authorization: "Basic abc def"',
            'Bearer abc.def.ghi',
            'data:image/png;base64,AAAA',
            'file:///Users/alice/private.pdf',
            '/Users/alice/private/report.pdf',
            'C:\\Users\\Alice\\private\\report.pdf',
        ].join(' | ');
        const redacted = redactLogText(input);

        expect(redacted).toContain('[redacted-secret]');
        expect(redacted).toContain('Bearer [redacted]');
        expect(redacted).toContain('data:[redacted]');
        expect(redacted).toContain('file://[redacted]');
        expect(redacted).toContain('/Users/[redacted]');
        expect(redacted).toContain('C:\\Users\\[redacted]');
        expect(redacted).not.toContain('super-secret');
        expect(redacted).not.toContain('abc def');
        expect(redacted).not.toContain('abc.def.ghi');
        expect(redacted).not.toContain('AAAA');
        expect(redacted).not.toContain('Alice');
    });
    it('redacts query text containing URL-canonicalized delimiter characters', () => {
        expect(redactLogText('https://user:pass@host.test/path?token=sec"ret&next=a<b>c')).toBe(
            'https://[redacted]@host.test/path?token=[redacted]&next=[redacted]',
        );
    });
    it('retains home-path masking inside HTTP URL paths', () => {
        expect(
            redactLogText(
                'https://host.test/Users/alice/private/report.pdf?download=yes https://host.test/C:/Users/Alice/private/report.pdf',
            ),
        ).toBe('https://host.test/Users/[redacted]?download=[redacted] https://host.test/C:/Users/[redacted]');
    });
});
