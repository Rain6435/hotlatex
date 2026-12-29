# Starts Biber where there are no other programs to run.
#
# Biber asks `kpsewhich` for files outside the project. There are no processes here, so this looks
# such files up in the list of the TeX tree instead, as `kpsewhich` does.
use strict;
use warnings;

BEGIN {
    require File::Temp;
    require IPC::Cmd;
    require IPC::Run3;

    # The files are gone when the program ends, and folders can't be entered to clean them.
    $File::Temp::KEEP_ALL = 1;

    my $names;
    my $find = sub {
        my $name = shift;
        return "$name\n" if -f $name;
        unless (defined $names) {
            open my $list, '<:raw', '/texmf/ls-R' or return '';
            local $/;
            $names = <$list>;
        }
        my $folder = $name =~ s{\A(.*)/}{}s ? "/$1" : '';
        pos($names) = 0;
        while ($names =~ /^\Q$name\E$/mg) {
            my $start = rindex($names, ':', $-[0]);
            my $line = rindex($names, "\n", $start) + 1;
            my $found = substr($names, $line, $start - $line);
            $found =~ s{\A\./}{};
            # `BIBINPUTS` in texmf.cnf
            return "/texmf/$found/$name\n"
                if $found =~ m{\A(?:\w[\w-]*/)?bibtex/bib(?:/|\z)} && $found =~ /\Q$folder\E\z/;
        }
        return '';
    };

    no warnings 'redefine', 'once';
    *IPC::Cmd::can_run = sub { $_[0] eq 'kpsewhich' ? $_[0] : undef };
    *IPC::Run3::run3 = sub {
        my ($command, undef, $output, $errors) = @_;
        $$output = $$errors = '';
        if (ref $command eq 'ARRAY' && $command->[0] eq 'kpsewhich') {
            $$output = $find->($command->[1]);
            $? = $$output eq '' ? 256 : 0;
        } else {
            $? = -1;
        }
        return 1;
    };

}

# What Biber loads for a bibliography, now rather than when it is needed: the host keeps a copy of
# the memory with all of it. The parts for each input and output format are missing, since they look
# at the document's data model as soon as they are loaded, and so is `Business::ISBN`, which looks for
# a file in the project.
use Biber;
use Biber::Annotation;
use Biber::Date::Format;
use Biber::Entry::Name;
use Biber::Entry::Names;
use Biber::Internals;
use Biber::LaTeX::Recode;
use Biber::Output::base;
use Biber::UCollate;
use Business::ISMN;
use Business::ISSN;
use File::Slurper;
use Getopt::Long;
use IO::File;
use List::AllUtils;
use Log::Log4perl::Appender::File;
use Log::Log4perl::Appender::Screen;
use Log::Log4perl::Layout::PatternLayout;
use Log::Log4perl::Layout::SimpleLayout;
use Pod::Usage;
use Text::BibTeX;
use Text::BibTeX::Name;
use Text::BibTeX::NameFormat;
use Text::Wrap;
use URI;
use URI::http;
use URI::https;
use Unicode::Collate::Locale;
use Unicode::UCD;
use XML::LibXML::Simple;
use sigtrap;

$0 = '/texmf/perl/bin/biber';
do $0;
die $@ || $! || 'biber did not start';
