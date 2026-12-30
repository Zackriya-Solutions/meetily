import { RefObject, useEffect, useRef } from "react";

interface UseAutoScrollProps {
    /** Element that scrolls */
    scrollRef: RefObject<HTMLDivElement | null>;
    /** Element inside it that grows as transcripts arrive */
    contentRef: RefObject<HTMLDivElement | null>;
    disableAutoScroll?: boolean; // Completely disable auto-scroll behavior (for meeting details page)
}

// Threshold in pixels to consider "at the bottom"
const SCROLL_THRESHOLD = 100;

/**
 * Custom hook to manage auto-scrolling behavior for transcript
 *
 * Features:
 * - Keeps the newest transcript in view while it is added, revealed, and measured
 * - Pauses auto-scroll when user manually scrolls up
 * - Resumes auto-scroll when user scrolls back to the bottom
 *
 * @returns Ref that is true while auto-scroll controls the scroll position
 */
export function useAutoScroll({ scrollRef, contentRef, disableAutoScroll = false }: UseAutoScrollProps) {
    const isFollowingRef = useRef(!disableAutoScroll);

    useEffect(() => {
        const container = scrollRef.current;
        const content = contentRef.current;
        if (disableAutoScroll || !container || !content) return;

        let lastScrollTop = container.scrollTop;
        let lastScrollHeight = container.scrollHeight;

        const handleScroll = () => {
            const { scrollTop, scrollHeight, clientHeight } = container;
            const distanceToBottom = scrollHeight - scrollTop - clientHeight;
            const isScrollingDown = scrollTop > lastScrollTop;

            if (distanceToBottom <= 2 || (isScrollingDown && distanceToBottom <= SCROLL_THRESHOLD)) {
                isFollowingRef.current = true;
            } else if (scrollTop < lastScrollTop && scrollHeight === lastScrollHeight) {
                // The browser also moves the view up when the content shrinks, so
                // only an upward move in unchanged content is the user's.
                isFollowingRef.current = false;
            }
            lastScrollTop = scrollTop;
            lastScrollHeight = scrollHeight;
        };

        const resizeObserver = new ResizeObserver(() => {
            if (isFollowingRef.current) {
                container.scrollTop = container.scrollHeight;
            }
            handleScroll();
        });

        container.addEventListener("scroll", handleScroll, { passive: true });
        resizeObserver.observe(container);
        resizeObserver.observe(content);

        return () => {
            container.removeEventListener("scroll", handleScroll);
            resizeObserver.disconnect();
        };
    }, [scrollRef, contentRef, disableAutoScroll]);

    return isFollowingRef;
}
