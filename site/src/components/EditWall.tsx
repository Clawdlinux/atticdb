import { EDIT_TEST } from "@/content/bench";
import styles from "./EditWall.module.css";

export default function EditWall() {
  return (
    <div
      className={styles.wall}
      role="img"
      aria-label={`${EDIT_TEST.edits} lit boxes, 1 for each saved edit. None are missing.`}
    >
      {Array.from({ length: EDIT_TEST.edits }, (_, i) => (
        <span key={i} />
      ))}
    </div>
  );
}
