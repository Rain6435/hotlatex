/* Folders and copies of file descriptors, which Biber needs and the TeX programs do not.
 *
 * Part of `host.c` for Perl. The host only knows files by their whole path and one number for each
 * open file, so the rest stays in here.
 */
#include <sys/uio.h>

#define WASI_BADF 8

#define WASI(name)                                                                                 \
    __attribute__((import_module("wasi_snapshot_preview1"), import_name(#name))) extern

WASI(fd_read) int wasi_read(int fd, const struct iovec *list, size_t count, size_t *size);
WASI(fd_write) int wasi_write(int fd, const struct iovec *list, size_t count, size_t *size);
WASI(fd_seek) int wasi_seek(int fd, int64_t offset, int whence, uint64_t *position);
WASI(fd_close) int wasi_close(int fd);

/* Folders made for temporary files. */
static char *made_folders[16];

static int find_folder(const char *path) {
    size_t length = strlen(path);
    while (length > 1 && path[length - 1] == '/')
        length--;
    for (int i = 0; i < 16; i++)
        if (made_folders[i] != NULL && strncmp(made_folders[i], path, length) == 0 &&
            made_folders[i][length] == '\0')
            return i;
    return -1;
}

static int make_folder(const char *path) {
    int size;
    if (find_folder(path) >= 0 || host_stat(path, &size) != 0)
        return -EEXIST;
    for (int i = 0; i < 16; i++)
        if (made_folders[i] == NULL)
            return (made_folders[i] = strdup(path)) != NULL ? 0 : -ENOMEM;
    return -ENOSPC;
}

static int remove_folder(const char *path) {
    int i = find_folder(path);
    if (i < 0)
        return -ENOENT;
    free(made_folders[i]);
    made_folders[i] = NULL;
    return 0;
}

/* The host's descriptor for each of the program's, plus one so that 0 means closed. */
#define DESCRIPTORS 256
static int host_fd[DESCRIPTORS] = {1, 2, 3};

static int real_fd(int fd) { return fd < 0 || fd >= DESCRIPTORS ? -1 : host_fd[fd] - 1; }

static int new_fd(int real, int from) {
    for (int fd = from < 0 ? 0 : from; fd < DESCRIPTORS; fd++)
        if (host_fd[fd] == 0) {
            host_fd[fd] = real + 1;
            return fd;
        }
    return -EMFILE;
}

static int close_fd(int fd) {
    int real = real_fd(fd);
    if (real < 0)
        return WASI_BADF;
    host_fd[fd] = 0;
    for (int other = 0; other < DESCRIPTORS; other++)
        if (host_fd[other] == real + 1)
            return 0;
    return wasi_close(real);
}

static int open_fd(const char *path, int write, int append) {
    int real = host_open(path, write, append);
    if (real < 0)
        return real;
    int fd = new_fd(real, 0);
    if (fd < 0)
        wasi_close(real);
    return fd;
}

int __syscall_dup(int fd) { return real_fd(fd) < 0 ? -EBADF : new_fd(real_fd(fd), 0); }

int __syscall_dup3(int fd, int as, int flags) {
    if (real_fd(fd) < 0 || as < 0 || as >= DESCRIPTORS)
        return -EBADF;
    if (fd != as) {
        int real = real_fd(fd);
        close_fd(as);
        host_fd[as] = real + 1;
    }
    return as;
}

/* These take the place of the imports that libc calls by the same names. */
#define INSTEAD_OF(name) __asm__("__wasi_" #name)
int read_fd(int fd, const struct iovec *list, size_t count, size_t *size) INSTEAD_OF(fd_read);
int write_fd(int fd, const struct iovec *list, size_t count, size_t *size) INSTEAD_OF(fd_write);
int seek_fd(int fd, int64_t offset, int whence, uint64_t *position) INSTEAD_OF(fd_seek);
int end_fd(int fd) INSTEAD_OF(fd_close);

int read_fd(int fd, const struct iovec *list, size_t count, size_t *size) {
    return wasi_read(real_fd(fd), list, count, size);
}

int write_fd(int fd, const struct iovec *list, size_t count, size_t *size) {
    return wasi_write(real_fd(fd), list, count, size);
}

int seek_fd(int fd, int64_t offset, int whence, uint64_t *position) {
    return wasi_seek(real_fd(fd), offset, whence, position);
}

int end_fd(int fd) { return close_fd(fd); }
