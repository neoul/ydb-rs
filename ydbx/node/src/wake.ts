// The pipe that wakes the thread of a peer. The thread waits in poll(2) on this pipe and
// on the fd of the peer. It cannot use koffi.node.poll: a thread that ends with such a
// watch open stops the process with a segmentation fault (koffi 3.5.0).
import koffi from "koffi";

const libc = koffi.load("libc.so.6");
koffi.struct("ydbx_pollfd", { fd: "int", events: "short", revents: "short" });
const pipe2 = libc.func("int pipe2(_Out_ int *fds, int flags)");
const poll = libc.func("int poll(_Inout_ ydbx_pollfd *fds, unsigned long count, int timeout)");
const read = libc.func("long read(int fd, _Out_ uint8_t *buffer, size_t size)");
const write = libc.func("long write(int fd, const uint8_t *buffer, size_t size)");
const close = libc.func("int close(int fd)");

// Linux
const O_NONBLOCK = 0o4000;
const O_CLOEXEC = 0o2000000;
const POLLIN = 1;

export interface Pipe {
  read: number;
  write: number;
}

export function openPipe(): Pipe {
  const fds = [0, 0];
  if (pipe2(fds, O_NONBLOCK | O_CLOEXEC) !== 0) throw new Error("cannot make a pipe");
  return { read: fds[0], write: fds[1] };
}

export function closePipe(pipe: Pipe): void {
  close(pipe.read);
  close(pipe.write);
}

// A full pipe has a wake that waits already.
export function wake(pipe: Pipe): void {
  write(pipe.write, Buffer.from([0]), 1);
}

// Wait until the pipe or `fd` is readable, at most `timeout` ms. An fd of -1 is not watched.
export function wait(pipe: Pipe, fd: number, timeout: number): void {
  const fds = [
    { fd: pipe.read, events: POLLIN, revents: 0 },
    { fd, events: POLLIN, revents: 0 },
  ];
  poll(fds, 2, timeout);
  const buffer = Buffer.alloc(64);
  while (read(pipe.read, buffer, buffer.length) > 0);
}
