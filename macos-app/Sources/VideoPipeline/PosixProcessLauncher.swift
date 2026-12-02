#if os(macOS)
    import Darwin
    import Dispatch
    import Foundation
    import VideoPipelineCore

    enum PosixLaunchError: Error, LocalizedError {
        case pipeFailed(Int32)
        case setupFailed(String, Int32)
        case spawnFailed(String, Int32)

        var errorDescription: String? {
            switch self {
            case .pipeFailed(let code):
                return "Cannot create output pipe: \(String(cString: strerror(code)))"
            case .setupFailed(let step, let code):
                return "Cannot prepare process start (\(step)): \(String(cString: strerror(code)))"
            case .spawnFailed(let path, let code):
                return "Cannot start \(path): \(String(cString: strerror(code)))"
            }
        }
    }

    final class PosixChildProcess: ChildProcess {
        let pid: Int32

        init(pid: Int32) {
            self.pid = pid
        }

        /// SIGTERM to the child only; the service stops its own children.
        func terminate() {
            _ = kill(pid, SIGTERM)
        }

        /// SIGKILL to the whole process group. The child leads its own group (POSIX_SPAWN_SETPGROUP with
        /// group 0), so the group id equals the pid. A missing group (ESRCH) is ignored.
        func killGroup() {
            _ = kill(-pid, SIGKILL)
        }
    }

    /// Set by the exit thread, read by the status reader (which must keep polling until the child is gone).
    private final class ExitFlag: @unchecked Sendable {
        private let lock = NSLock()
        private var value = false

        var isSet: Bool {
            lock.lock()
            defer { lock.unlock() }
            return value
        }

        func set() {
            lock.lock()
            value = true
            lock.unlock()
        }
    }

    /// Starts services with `posix_spawn`, **directly** (no shell, no wrapper): `VP_EXIT_WITH_PARENT`
    /// (#277) watches the parent PID, which must be the app. The child gets its own process group so
    /// SIGKILL can reach leftover grandchildren (ffmpeg, SvtAv1EncApp). stdin is `/dev/null`, stdout and
    /// stderr share one pipe (one ordered log stream), and no other file descriptor of the app leaks into
    /// the child (POSIX_SPAWN_CLOEXEC_DEFAULT).
    ///
    /// Status channel (#283): with a `status` handler, a private FIFO (mode 0600) is created per launch in
    /// the temporary directory, its read end is opened *before* the spawn (the services open the write end
    /// non-blocking and give up when nobody reads), and `VP_STATUS_PIPE` carries its path. The FIFO is
    /// removed after the child exited. If it cannot be created the child starts without a status channel.
    final class PosixProcessLauncher: ProcessLauncher {
        private static let counterLock = NSLock()
        private static var counter = 0

        /// Creates the FIFO and opens its read end (blocking mode). Nil on any failure.
        private static func openStatusPipe() -> (path: String, fd: Int32)? {
            counterLock.lock()
            counter += 1
            let number = counter
            counterLock.unlock()
            let name = "videopipeline-\(getpid())-\(number).status"
            let path = (NSTemporaryDirectory() as NSString).appendingPathComponent(name)
            // A leftover from a crashed run with the same process id.
            unlink(path)
            guard mkfifo(path, 0o600) == 0 else {
                NSLog("VideoPipeline: cannot create status pipe %@: errno %d", path, errno)
                return nil
            }
            let fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC)
            guard fd >= 0 else {
                NSLog("VideoPipeline: cannot open status pipe %@: errno %d", path, errno)
                unlink(path)
                return nil
            }
            // Reads must block (the reader thread polls on EOF); only the open had to be non-blocking.
            let flags = fcntl(fd, F_GETFL)
            if flags >= 0 {
                _ = fcntl(fd, F_SETFL, flags & ~O_NONBLOCK)
            }
            return (path, fd)
        }

        func launch(
            _ command: LaunchCommand,
            environment: [String: String],
            output: @escaping (Data) -> Void,
            status: ((Data) -> Void)?,
            exit onExit: @escaping (ExitStatus) -> Void
        ) throws -> ChildProcess {
            var fds: [Int32] = [0, 0]
            guard pipe(&fds) == 0 else {
                throw PosixLaunchError.pipeFailed(errno)
            }
            let readFD = fds[0]
            let writeFD = fds[1]
            _ = fcntl(readFD, F_SETFD, FD_CLOEXEC)
            _ = fcntl(writeFD, F_SETFD, FD_CLOEXEC)

            var attributes: posix_spawnattr_t? = nil
            var actions: posix_spawn_file_actions_t? = nil
            posix_spawnattr_init(&attributes)
            posix_spawn_file_actions_init(&actions)
            defer {
                posix_spawnattr_destroy(&attributes)
                posix_spawn_file_actions_destroy(&actions)
            }

            var statusPipe: (path: String, fd: Int32)?
            if status != nil {
                statusPipe = PosixProcessLauncher.openStatusPipe()
            }
            func discardStatusPipe() {
                if let fifo = statusPipe {
                    close(fifo.fd)
                    unlink(fifo.path)
                }
            }
            var childEnvironment = environment
            if let fifo = statusPipe {
                childEnvironment["VP_STATUS_PIPE"] = fifo.path
            }

            let argvStrings = [command.executable] + command.arguments
            let envStrings = childEnvironment.map { "\($0.key)=\($0.value)" }
            var argv: [UnsafeMutablePointer<CChar>?] = argvStrings.map { strdup($0) } + [nil]
            var envp: [UnsafeMutablePointer<CChar>?] = envStrings.map { strdup($0) } + [nil]
            defer {
                for pointer in argv { free(pointer) }
                for pointer in envp { free(pointer) }
            }

            var pid: pid_t = 0
            var rc = posix_spawnattr_setflags(&attributes, Int16(POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_CLOEXEC_DEFAULT))
            if rc == 0 { rc = posix_spawnattr_setpgroup(&attributes, 0) }
            if rc == 0 { rc = posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0) }
            if rc == 0 { rc = posix_spawn_file_actions_adddup2(&actions, writeFD, 1) }
            if rc == 0 { rc = posix_spawn_file_actions_adddup2(&actions, writeFD, 2) }
            if rc != 0 {
                close(readFD)
                close(writeFD)
                discardStatusPipe()
                throw PosixLaunchError.setupFailed("spawn attributes", rc)
            }

            // posix_spawn does not search PATH; posix_spawnp does (only for bare names, e.g. in development).
            if command.executable.contains("/") {
                rc = posix_spawn(&pid, command.executable, &actions, &attributes, &argv, &envp)
            } else {
                rc = posix_spawnp(&pid, command.executable, &actions, &attributes, &argv, &envp)
            }
            // The parent must not keep the write end open, or the reader never sees EOF.
            close(writeFD)
            if rc != 0 {
                close(readFD)
                discardStatusPipe()
                throw PosixLaunchError.spawnFailed(command.executable, rc)
            }

            let childPID = pid
            let readerDone = DispatchSemaphore(value: 0)
            let exitFlag = ExitFlag()
            let activeFifo = statusPipe

            if let fifo = activeFifo, let handler = status {
                DispatchQueue.global(qos: .utility).async {
                    let capacity = 8192
                    var buffer = [UInt8](repeating: 0, count: capacity)
                    while true {
                        let count = read(fifo.fd, &buffer, capacity)
                        if count > 0 {
                            handler(Data(buffer[0..<count]))
                        } else if count < 0 && errno == EINTR {
                            continue
                        } else if count < 0 {
                            break
                        } else if exitFlag.isSet {
                            // EOF and the child is gone: everything it wrote has been read.
                            break
                        } else {
                            // EOF while no writer is connected (before the service opened the pipe, or
                            // between two writers): wait a little and try again.
                            usleep(200_000)
                        }
                    }
                    close(fifo.fd)
                    unlink(fifo.path)
                }
            }

            DispatchQueue.global(qos: .utility).async {
                let capacity = 8192
                var buffer = [UInt8](repeating: 0, count: capacity)
                while true {
                    let count = read(readFD, &buffer, capacity)
                    if count > 0 {
                        output(Data(buffer[0..<count]))
                    } else if count < 0 && errno == EINTR {
                        continue
                    } else {
                        break
                    }
                }
                close(readFD)
                readerDone.signal()
            }

            DispatchQueue.global(qos: .utility).async {
                var waitStatus: Int32 = 0
                var result: pid_t
                repeat {
                    result = waitpid(childPID, &waitStatus, 0)
                } while result < 0 && errno == EINTR
                let exitStatus: ExitStatus = result < 0 ? .exited(-1) : ExitStatus(waitStatus: waitStatus)
                exitFlag.set()
                if let fifo = activeFifo {
                    // Backstop if the status reader is stuck on a writer that is still open somewhere.
                    DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 5) {
                        unlink(fifo.path)
                    }
                }
                // A grandchild that still holds the pipe must not delay the exit report forever.
                _ = readerDone.wait(timeout: .now() + 1)
                onExit(exitStatus)
            }

            return PosixChildProcess(pid: childPID)
        }
    }
#endif
