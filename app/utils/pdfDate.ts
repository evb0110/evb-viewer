import { isPdfDateString, type TPdfDateString } from '@contracts/pdfDateString';

export function toPdfDateString(date: Date = new Date()): TPdfDateString {
    const year = String(date.getFullYear()).padStart(4, '0');
    const month = String(date.getMonth() + 1).padStart(2, '0');
    const day = String(date.getDate()).padStart(2, '0');
    const hours = String(date.getHours()).padStart(2, '0');
    const minutes = String(date.getMinutes()).padStart(2, '0');
    const seconds = String(date.getSeconds()).padStart(2, '0');

    const timezoneMinutes = -date.getTimezoneOffset();
    const sign = timezoneMinutes >= 0 ? '+' : '-';
    const absOffset = Math.abs(timezoneMinutes);
    const offsetHours = String(Math.floor(absOffset / 60)).padStart(2, '0');
    const offsetMinutes = String(absOffset % 60).padStart(2, '0');

    const value = `D:${year}${month}${day}${hours}${minutes}${seconds}${sign}${offsetHours}'${offsetMinutes}'`;
    if (!isPdfDateString(value)) {
        throw new Error(`Formatted PDF date is not a valid PDF date string: ${value}`);
    }
    return value;
}
