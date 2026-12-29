"""Register the real system polkit agent for one installed Linux viewer.
The account and its random password exist only for this prompt on a hosted VM.
No terminal data or password is printed or written to the evidence directory.
"""
import os
import pty
import re
import secrets
import select
import signal
import subprocess as sp
import sys
import termios
import time
from pathlib import Path


def sudo(*args, data=None):
    sp.run(['sudo', '-n', *args], input=data, check=True, timeout=15)


def prompt(master, pattern, timeout):
    deadline = time.monotonic() + timeout
    text = ''
    while time.monotonic() < deadline:
        if select.select([master], [], [], .2)[0]:
            text += os.read(master, 4096).decode('utf8', 'replace')
        if re.search(pattern, text, re.I):
            # pkttyagent prints the prompt before it flushes input and disables echo.
            if re.search(r'Password\s*:', text, re.I) and termios.tcgetattr(master)[3] & termios.ECHO:
                continue
            return text
    raise TimeoutError('Missing polkit prompt or confirmation')


def authorize(pid, ready):
    if (os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted' or os.getuid() == 0 or
            os.environ.get('EVB_INSTALLED_UPDATE_CHECK') != 'true' or
            Path(f'/proc/{pid}/exe').resolve() != Path('/usr/bin/evb-viewer').resolve()):
        raise RuntimeError('Expected the installed reader on a hosted Linux desktop')
    account = 'evbcanary'
    # Leave time for userdel within the caller's 180-second command timeout.
    deadline = time.monotonic() + 180 - 15
    secret = secrets.token_hex(24)
    sudo('useradd', '-M', '-G', 'sudo', '-s', '/bin/bash', account)
    try:
        sudo('chpasswd', data=(account + ':' + secret + '\n').encode())
        read_fd, write_fd = os.pipe()
        agent, master = pty.fork()
        if agent == 0:
            os.close(read_fd)
            os.set_inheritable(write_fd, True)
            os.environ['LC_ALL'] = 'C'
            try:
                os.execlp('pkttyagent', 'pkttyagent', '--process', str(pid), '--notify-fd', str(write_fd))
            finally:
                os._exit(127)
        try:
            os.close(write_fd)
            if not select.select([read_fd], [], [], 12)[0]:
                raise TimeoutError('polkit registration timeout')
            if os.waitpid(agent, os.WNOHANG)[0]:
                agent = None
                raise RuntimeError('polkit agent registration failed')
            reader = os.pidfd_open(pid)
            Path(ready).touch(exist_ok=False)
            question = prompt(master, r'choose (?:an )?identity[^:]*:|Password\s*:', 55)
            if 'com.evb.viewer.update' not in question:
                raise RuntimeError('Unexpected polkit action')
            if 'choose' in question.lower():
                choice, = re.findall(r'^\s*(\d+)\.\s*[^\r\n]*\bevbcanary\b', question, re.M)
                os.write(master, (choice + '\n').encode())
                prompt(master, r'Password\s*:', 15)
            elif not re.search(r'\bevbcanary\b', question):
                raise RuntimeError('Expected the disposable account')
            os.write(master, (secret + '\n').encode())
            prompt(master, r'AUTHENTICATION COMPLETE|AUTHENTICATION SUCCESSFUL', 25)
            # Success is printed before the agent replies to polkit. Keep it
            # registered until the old reader exits. reader.ts owns the timeout.
            select.select([reader], [], [], max(0, deadline - time.monotonic()))
        finally:
            os.close(read_fd)
            if agent is not None:
                os.kill(agent, signal.SIGTERM)
                os.waitpid(agent, 0)
            os.close(master)
    finally:
        sudo('userdel', account)


authorize(int(sys.argv[1]), sys.argv[2])
