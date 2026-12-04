import errno
import os
import sys


def main(args):
    import fcntl
    import termios

    error_fd = int(args[0])
    try:
        os.set_inheritable(error_fd, False)
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        os.execvp(args[1], args[1:])
    except OSError as exc:
        os.write(error_fd, str(exc.errno or errno.EIO).encode("ascii"))
        return 127


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
